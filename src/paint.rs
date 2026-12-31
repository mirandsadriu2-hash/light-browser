//! Draws the tab strip and toolbar with plain GDI.

use std::cell::{Cell, RefCell};

use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::GdiPlus::*;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, IsZoomed};

use crate::layout::{Hit, Rect};
use crate::glass::{self, Look, Scene};
use crate::{sleep, to_rect, with, App};

struct Theme {
    dark: bool,
    strip: COLORREF,
    bar: COLORREF,
    field: COLORREF,
    hover: COLORREF,
    text: COLORREF,
    dim: COLORREF,
    /// Titles of frozen and sleeping tabs.
    faint: COLORREF,
    accent: COLORREF,
    field_brush: HBRUSH,
    /// With a picture behind everything, surfaces are glass instead of plain colours.
    glass: Option<(Look, &'static [u8])>,
}

const fn rgb(hex: u32) -> COLORREF {
    COLORREF((hex >> 16) & 0xff | hex & 0xff00 | (hex & 0xff) << 16)
}

impl Theme {
    /// Whether Windows asks apps to be dark.
    fn windows_is_dark() -> bool {
        let mut light = 1u32;
        let mut size = 4u32;
        unsafe {
            let _ = RegGetValueW(
                HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                w!("AppsUseLightTheme"),
                RRF_RT_REG_DWORD,
                None,
                Some(&mut light as *mut u32 as *mut _),
                Some(&mut size),
            );
        }
        light == 0
    }

    /// `choice` and `background` are the settings.
    fn load(choice: &str, background: &str) -> Self {
        let dark = match choice {
            "light" => false,
            "dark" => true,
            _ => Self::windows_is_dark(),
        };
        let c = if dark {
            [0x1e1f23, 0x35363b, 0x26272b, 0x47484e, 0xf0f0f2, 0xa6a7ad, 0x8ab4f8, 0x72737a]
        } else {
            [0xdfe3e8, 0xffffff, 0xeef1f4, 0xd0d6dd, 0x1b1f24, 0x5f6770, 0x1669c9, 0x969da6]
        };
        let field_brush = unsafe { CreateSolidBrush(rgb(c[2])) };
        let glass = glass::picture(background).map(|p| (Look::new(dark), p));
        let (text, dim, faint) = glass.map_or((c[4], c[5], c[7]), |(l, _)| (l.text, l.dim, l.faint));
        Theme {
            dark,
            strip: rgb(c[0]),
            bar: rgb(c[1]),
            field: rgb(c[2]),
            hover: rgb(c[3]),
            text: rgb(text),
            dim: rgb(dim),
            accent: rgb(c[6]),
            faint: rgb(faint),
            field_brush,
            glass,
        }
    }
}

impl Drop for Theme {
    fn drop(&mut self) {
        let _ = unsafe { DeleteObject(self.field_brush.into()) };
    }
}

thread_local! {
    static THEME: RefCell<Theme> = RefCell::new(Theme::load("system", "none"));
    static SCENE: RefCell<Option<Scene>> = const { RefCell::new(None) };
    static SMALL: RefCell<Option<glass::Small>> = const { RefCell::new(None) };
    /// The unpacked picture, kept only while the window is being resized.
    static UNPACKED: RefCell<Option<glass::Small>> = const { RefCell::new(None) };
    static RESIZING: Cell<bool> = const { Cell::new(false) };
    /// The pixels being drawn on, while glass is drawn.
    static CANVAS: Cell<Option<Pixels>> = const { Cell::new(None) };
    /// The even colour in the middle of the address field, for the text box on it.
    static WELL: Cell<Option<(u32, HBRUSH)>> = const { Cell::new(None) };
}

#[derive(Clone, Copy)]
struct Pixels {
    at: *mut u32,
    width: usize,
    height: usize,
    look: Look,
    dpi: i32,
}

impl Pixels {
    /// Runs `f` with the pixels and the picture. GDI must have finished drawing first.
    unsafe fn draw<R>(&self, f: impl FnOnce(&mut glass::Canvas, &Scene) -> R) -> Option<R> {
        let _ = GdiFlush();
        let px = std::slice::from_raw_parts_mut(self.at, self.width * self.height);
        let mut c = glass::Canvas { px, width: self.width, height: self.height };
        SCENE.with(|s| s.borrow().as_ref().map(|s| f(&mut c, s)))
    }

    unsafe fn pane(&self, r: Rect, radius: i32, tint: glass::Tint, shadow: bool, flat: bool) -> Option<u32> {
        self.draw(|c, s| c.pane(s, r, radius, tint, self.dpi as f32 / 96.0, shadow, flat))
    }
}

thread_local! {
    static LOGO: Option<Icon> = Icon::new(include_bytes!("../assets/logo.png"));
    /// GDI+ draws the smooth round corners; plain GDI leaves them jagged.
    static SMOOTH: usize = {
        let input = GdiplusStartupInput { GdiplusVersion: 1, ..Default::default() };
        let mut token = 0;
        unsafe { GdiplusStartup(&mut token, &input, std::ptr::null_mut()) };
        token
    };
}

fn theme<R>(f: impl FnOnce(&Theme) -> R) -> R {
    THEME.with(|t| f(&t.borrow()))
}

/// Switches to the theme setting's colours and draws the window again.
pub fn set_theme(hwnd: HWND, choice: &str, background: &str) {
    let new = Theme::load(choice, background);
    THEME.with(|t| t.replace(new));
    SCENE.with(|s| s.take());
    SMALL.with(|s| s.take());
    UNPACKED.with(|s| s.take());
    set_well(None);
    title_bar_theme(hwnd);
    menu_theme();
    let _ = unsafe { RedrawWindow(Some(hwnd), None, None, RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN) };
}

#[derive(Default)]
pub struct Fonts {
    pub text: HFONT,
    icon: HFONT,
    small_icon: HFONT,
    title: HFONT,
    letter: HFONT,
}

impl Fonts {
    pub fn new(dpi: i32) -> Self {
        let make = |size: i32, face: PCWSTR, quality: FONT_QUALITY| unsafe {
            CreateFontW(
                -size * dpi / 96, 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS, quality, 0, face,
            )
        };
        Fonts {
            text: make(13, w!("Segoe UI"), CLEARTYPE_QUALITY),
            // ClearType tints thin symbols green and red.
            icon: make(15, w!("Segoe MDL2 Assets"), ANTIALIASED_QUALITY),
            small_icon: make(10, w!("Segoe MDL2 Assets"), ANTIALIASED_QUALITY),
            title: make(36, w!("Segoe UI Light"), ANTIALIASED_QUALITY),
            letter: make(16, w!("Segoe UI Semibold"), ANTIALIASED_QUALITY),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for f in [self.text, self.icon, self.small_icon, self.title, self.letter] {
            if !f.is_invalid() {
                let _ = unsafe { DeleteObject(f.into()) };
            }
        }
    }
}

/// A decoded site logo.
pub struct Icon(*mut GpBitmap);

impl Icon {
    pub fn new(png: &[u8]) -> Option<Self> {
        SMOOTH.with(|_| ());
        let mut b = std::ptr::null_mut();
        unsafe {
            let stream = windows::Win32::UI::Shell::SHCreateMemStream(Some(png))?;
            GdipCreateBitmapFromStream(&stream, &mut b);
        }
        (!b.is_null()).then_some(Icon(b))
    }

    unsafe fn draw(&self, dc: HDC, r: Rect) {
        let mut g = std::ptr::null_mut();
        GdipCreateFromHDC(dc, &mut g);
        GdipSetInterpolationMode(g, InterpolationModeHighQualityBicubic);
        GdipDrawImageRectI(g, self.0 as *mut GpImage, r.x, r.y, r.w, r.h);
        GdipDeleteGraphics(g);
    }
}

impl Drop for Icon {
    fn drop(&mut self) {
        unsafe { GdipDisposeImage(self.0 as *mut GpImage) };
    }
}

/// Decodes the logos about to be drawn.
fn load_icons(a: &mut App) {
    if a.icons.len() > 150 {
        a.icons.clear();
    }
    let blank = a.active_tab().is_some_and(|t| t.url.is_empty());
    let mut sites: Vec<String> = a.tabs.iter().filter_map(|t| crate::blocker::site(&t.url)).map(String::from).collect();
    sites.extend(a.list.items.iter().filter_map(|s| crate::blocker::site(s.url.as_deref()?)).map(String::from));
    if blank {
        sites.extend(a.shortcuts.iter().map(|s| s.site.clone()));
    }
    for site in sites {
        if !a.icons.contains_key(&site) {
            let icon = a.store.icon(&site).and_then(|png| Icon::new(&png));
            a.icons.insert(site, icon);
        }
    }
}

fn icon_for<'a>(a: &'a App, url: &str) -> Option<&'a Icon> {
    a.icons.get(crate::blocker::site(url)?)?.as_ref()
}

fn title_bar_theme(hwnd: HWND) {
    let on = BOOL(theme(|t| t.dark) as i32);
    let _ = unsafe { DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &on as *const _ as *const _, 4) };
}

/// Makes Windows draw this program's menus dark in the dark theme. Windows has no public call
/// for it; if a version lacks this one, menus simply stay light.
fn menu_theme() {
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    let dark = theme(|t| t.dark);
    unsafe {
        // GDI+ has an `Ok` of its own.
        let Some(lib) = LoadLibraryW(w!("uxtheme.dll")).ok() else { return };
        // SetPreferredAppMode, exported only by number.
        if let Some(f) = GetProcAddress(lib, windows::core::PCSTR(135 as *const u8)) {
            const DEFAULT: i32 = 0;
            const FORCE_DARK: i32 = 2;
            let f: extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            f(if dark { FORCE_DARK } else { DEFAULT });
        }
        // FlushMenuThemes. Without it, menus keep the colours they were first drawn in.
        if let Some(f) = GetProcAddress(lib, windows::core::PCSTR(136 as *const u8)) {
            let f: extern "system" fn() = std::mem::transmute(f);
            f();
        }
    }
}

pub fn round_window(hwnd: HWND) {
    let round = DWMWCP_ROUND;
    let _ = unsafe { DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &round as *const _ as *const _, 4) };
}

/// A site's logo as a menu picture. The caller deletes it.
pub fn menu_logo(a: &mut App, url: &str) -> Option<HBITMAP> {
    let site = crate::blocker::site(url)?.to_string();
    if !a.icons.contains_key(&site) {
        let icon = a.store.icon(&site).and_then(|png| Icon::new(&png));
        a.icons.insert(site.clone(), icon);
    }
    let icon = a.icons.get(&site)?.as_ref()?;
    let size = 16 * a.dpi / 96;
    // PixelFormat32bppPARGB: menus need the see-through parts premultiplied.
    const FORMAT: i32 = 0xE200B;
    unsafe {
        let (mut b, mut g, mut out) = (std::ptr::null_mut(), std::ptr::null_mut(), HBITMAP::default());
        GdipCreateBitmapFromScan0(size, size, 0, FORMAT, None, &mut b);
        if b.is_null() {
            return None;
        }
        GdipGetImageGraphicsContext(b as *mut GpImage, &mut g);
        GdipSetInterpolationMode(g, InterpolationModeHighQualityBicubic);
        GdipDrawImageRectI(g, icon.0 as *mut GpImage, 0, 0, size, size);
        GdipDeleteGraphics(g);
        GdipCreateHBITMAPFromBitmap(b, &mut out, 0);
        GdipDisposeImage(b as *mut GpImage);
        (!out.is_invalid()).then_some(out)
    }
}

pub fn paint_list(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        let mut r = RECT::default();
        let _ = GetClientRect(hwnd, &mut r);
        with(load_icons);
        let mem = CreateCompatibleDC(Some(dc));
        let bmp = CreateCompatibleBitmap(dc, r.right.max(1), r.bottom.max(1));
        let old = SelectObject(mem, bmp.into());
        SetBkMode(mem, TRANSPARENT);
        theme(|t| with(|a| draw_list(mem, a, t, r)));
        let _ = BitBlt(dc, 0, 0, r.right, r.bottom, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        let _ = EndPaint(hwnd, &ps);
    }
}

unsafe fn draw_list(dc: HDC, a: &App, t: &Theme, area: RECT) {
    let px = |v: i32| v * a.dpi / 96;
    let center = DT_CENTER | DT_VCENTER | DT_SINGLELINE;
    let line = DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS;
    fill(dc, area, t.bar);
    for (i, s) in a.list.items.iter().enumerate() {
        let r = crate::suggest::row(a, i, area.right);
        let hovered = a.list.hover == Some(i);
        if hovered || a.list.chosen == Some(i) {
            round(dc, r, px(7), t.hover);
        }
        let at = Rect { x: r.x + px(11), y: r.y + (r.h - px(16)) / 2, w: px(16), h: px(16) };
        match s.url.as_deref().map(|u| icon_for(a, u)) {
            // A clock: searched before.
            None => label(dc, "\u{E81C}", at, a.fonts.icon, t.dim, center),
            Some(Some(icon)) => icon.draw(dc, at),
            Some(None) => label(dc, "\u{E774}", at, a.fonts.icon, t.dim, center),
        }
        let remove = crate::suggest::remove_button(a, i, area.right);
        let x = at.x + at.w + px(12);
        let mut end = remove.x - px(8);
        if let Some(site) = s.url.as_deref().and_then(crate::blocker::site) {
            // The site on the right, so two pages with one title can be told apart.
            let w = px(120).min((end - x) / 3);
            label(dc, site, Rect { x: end - w, w, ..r }, a.fonts.text, t.dim, line | DT_RIGHT);
            end -= w + px(10);
        }
        label(dc, &s.text, Rect { x, w: end - x, ..r }, a.fonts.text, t.text, line);
        if hovered {
            if a.list.on_remove {
                round(dc, remove, remove.h / 2, t.bar);
            }
            label(dc, "\u{E711}", remove, a.fonts.small_icon, t.text, center);
        }
    }
}

pub fn is_dark() -> bool {
    theme(|t| t.dark)
}

/// Fills a window that waits for its page.
pub fn background(hwnd: HWND, dc: HDC) {
    let mut r = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut r);
        fill(dc, r, theme(|t| t.field));
    }
}

/// Remembers the colour behind the address text. True if it changed.
fn set_well(color: Option<u32>) -> bool {
    let old = WELL.get();
    if old.map(|w| w.0) == color {
        return false;
    }
    unsafe {
        WELL.set(color.map(|c| (c, CreateSolidBrush(rgb(c)))));
        if let Some((_, brush)) = old {
            let _ = DeleteObject(brush.into());
        }
    }
    true
}

pub fn color_edit(dc: HDC) -> LRESULT {
    theme(|t| unsafe {
        SetTextColor(dc, t.text);
        if let Some((color, brush)) = WELL.get() {
            SetBkColor(dc, rgb(color));
            return LRESULT(brush.0 as isize);
        }
        SetBkColor(dc, t.field);
        LRESULT(t.field_brush.0 as isize)
    })
}

unsafe fn fill(dc: HDC, r: RECT, color: COLORREF) {
    let b = CreateSolidBrush(color);
    FillRect(dc, &r, b);
    let _ = DeleteObject(b.into());
}

unsafe fn round(dc: HDC, r: Rect, radius: i32, color: COLORREF) {
    if let Some(p) = CANVAS.get() {
        // The theme's surfaces turn to glass; other colours stay solid.
        let tint = theme(|t| match color {
            c if c == t.field => Some(p.look.well),
            c if c == t.hover => Some(p.look.hover),
            c if c == t.bar || c == t.strip => Some(p.look.pill),
            _ => None,
        });
        if let Some(tint) = tint {
            p.pane(r, radius, tint, false, false);
            return;
        }
    }
    shape(dc, r, radius, color, None);
}

/// The user started or stopped dragging the window's edge.
pub fn resizing(hwnd: HWND, on: bool) {
    RESIZING.set(on);
    if !on && UNPACKED.with(|u| u.take()).is_some() {
        // Once more, properly.
        SCENE.with(|s| s.borrow_mut().as_mut().map(|s| s.sharp = None));
        let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
    }
}

/// GDI+'s name for pixels as `0x00RRGGBB`.
const RGB32: i32 = 0x22009;

/// Fits the picture over `width` by `height`, cutting off what does not fit.
unsafe fn fit(picture: &Icon, width: i32, height: i32) -> Option<Vec<u32>> {
    let (mut w, mut h) = (0u32, 0u32);
    GdipGetImageWidth(picture.0 as *mut GpImage, &mut w);
    GdipGetImageHeight(picture.0 as *mut GpImage, &mut h);
    if w == 0 || h == 0 {
        return None;
    }
    let (left, top, step) = glass::cover(w as f32, h as f32, width as f32, height as f32);
    let mut px = vec![0u32; (width * height) as usize];
    let (mut b, mut g) = (std::ptr::null_mut(), std::ptr::null_mut());
    GdipCreateBitmapFromScan0(width, height, width * 4, RGB32, Some(px.as_mut_ptr() as *const u8), &mut b);
    if b.is_null() {
        return None;
    }
    GdipGetImageGraphicsContext(b as *mut GpImage, &mut g);
    GdipSetInterpolationMode(g, InterpolationModeBilinear);
    GdipSetPixelOffsetMode(g, PixelOffsetModeHalf);
    let done = GdipDrawImageRectRect(
        g, picture.0 as *mut GpImage, 0.0, 0.0, width as f32, height as f32,
        left, top, width as f32 * step, height as f32 * step, UnitPixel, std::ptr::null(), 0, std::ptr::null_mut(),
    );
    GdipDeleteGraphics(g);
    GdipDisposeImage(b as *mut GpImage);
    (done.0 == 0).then_some(px)
}

/// Makes sure the picture fits the window. `whole` if it is shown itself, not only through glass.
fn prepare_scene(width: i32, height: i32, whole: bool) -> bool {
    let Some((jpeg, dark)) = theme(|t| t.glass.map(|(_, p)| (p, t.dark))) else { return false };
    SMALL.with(|s| {
        let mut s = s.borrow_mut();
        if s.is_none() {
            const SIZE: (i32, i32) = (448, 280);
            let px = unsafe { Icon::new(jpeg).and_then(|p| fit(&p, SIZE.0, SIZE.1)) };
            *s = px.map(|px| glass::Small { px, width: SIZE.0 as usize, height: SIZE.1 as usize });
        }
        let Some(small) = s.as_ref() else { return false };
        SCENE.with(|s| {
            let mut s = s.borrow_mut();
            let (w, h) = (width as usize, height as usize);
            if !s.as_ref().is_some_and(|s| (s.width, s.height) == (w, h)) {
                *s = Some(Scene::new(small, w, h, dark));
            }
            let Some(s) = s.as_mut() else { return false };
            if !whole {
                s.sharp = None;
            } else if s.sharp.is_none() {
                s.sharp = UNPACKED.with(|u| unsafe {
                    let mut u = u.borrow_mut();
                    if !RESIZING.get() {
                        return Icon::new(jpeg).and_then(|p| fit(&p, width, height));
                    }
                    if u.is_none() {
                        const SIZE: (i32, i32) = (1600, 1000);
                        let px = Icon::new(jpeg).and_then(|p| fit(&p, SIZE.0, SIZE.1));
                        *u = px.map(|px| glass::Small { px, width: SIZE.0 as usize, height: SIZE.1 as usize });
                    }
                    u.as_ref().map(|p| p.rough(w, h))
                });
            }
            true
        })
    })
}

/// A rounded rectangle, filled, or outlined if `line` gives a width.
unsafe fn shape(dc: HDC, r: Rect, radius: i32, color: COLORREF, line: Option<i32>) {
    if r.w <= 0 || r.h <= 0 {
        return;
    }
    SMOOTH.with(|_| ());
    let c = color.0;
    let argb = 0xff00_0000 | (c & 0xff) << 16 | c & 0xff00 | (c >> 16) & 0xff;
    let (mut g, mut path) = (std::ptr::null_mut(), std::ptr::null_mut());
    GdipCreateFromHDC(dc, &mut g);
    GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
    GdipCreatePath(FillModeAlternate, &mut path);
    // Pixel edges for a fill; the middle of the line for an outline.
    let inset = line.map_or(-0.5, |w| w as f32 / 2.0 - 0.5);
    let (x, y) = (r.x as f32 + inset, r.y as f32 + inset);
    let (w, h) = (r.w as f32 - 1.0 - 2.0 * inset, r.h as f32 - 1.0 - 2.0 * inset);
    let d = (radius as f32 * 2.0).min(w).min(h);
    GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
    GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
    GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
    GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
    GdipClosePathFigure(path);
    match line {
        None => {
            let mut b = std::ptr::null_mut();
            GdipCreateSolidFill(argb, &mut b);
            GdipFillPath(g, b as *mut GpBrush, path);
            GdipDeleteBrush(b as *mut GpBrush);
        }
        Some(width) => {
            let mut p = std::ptr::null_mut();
            GdipCreatePen1(argb, width as f32, UnitPixel, &mut p);
            GdipDrawPath(g, p, path);
            GdipDeletePen(p);
        }
    }
    GdipDeletePath(path);
    GdipDeleteGraphics(g);
}

unsafe fn label(dc: HDC, text: &str, r: Rect, font: HFONT, color: COLORREF, format: DRAW_TEXT_FORMAT) {
    let mut s: Vec<u16> = text.encode_utf16().collect();
    if s.is_empty() || r.w <= 0 {
        return;
    }
    let old = SelectObject(dc, font.into());
    SetTextColor(dc, color);
    DrawTextW(dc, &mut s, &mut to_rect(r), format | DT_NOPREFIX);
    SelectObject(dc, old);
}

pub fn paint(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        let mut r = RECT::default();
        let _ = GetClientRect(hwnd, &mut r);
        with(load_icons);
        // Drawn off-screen first, against flicker. Below the toolbar only if no page covers it.
        let chrome = with(|a| {
            let l = a.layout();
            if a.active_tab().is_some_and(|t| t.controller.is_none()) { l.height } else { l.chrome_h() }
        })
        .unwrap_or(0);
        if chrome > 0 && r.right > 0 {
            let mem = CreateCompatibleDC(Some(dc));
            let mut bits = std::ptr::null_mut();
            let mut bmp = HBITMAP::default();
            // Only the new tab page shows the picture itself; elsewhere the toolbar's glass is enough.
            let blank = with(|a| a.active_tab().is_some_and(|t| t.url.is_empty())) == Some(true);
            if prepare_scene(r.right, r.bottom, blank) {
                let info = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: r.right,
                        // Negative: top row first.
                        biHeight: -chrome,
                        biPlanes: 1,
                        biBitCount: 32,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                bmp = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap_or_default();
            }
            if bmp.is_invalid() {
                bmp = CreateCompatibleBitmap(dc, r.right, chrome);
            }
            let old = SelectObject(mem, bmp.into());
            SetBkMode(mem, TRANSPARENT);
            let look = theme(|t| t.glass.map(|g| g.0));
            if let (Some(look), false) = (look, bits.is_null()) {
                let dpi = with(|a| a.dpi).unwrap_or(96);
                CANVAS.set(Some(Pixels { at: bits as *mut u32, width: r.right as usize, height: chrome as usize, look, dpi }));
            }
            theme(|t| {
                with(|a| {
                    draw_empty_page(mem, a, t);
                    if a.fullscreen.is_none() {
                        draw_chrome(mem, a, t);
                    }
                })
            });
            CANVAS.set(None);
            let _ = BitBlt(dc, 0, 0, r.right, chrome, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem);
        }
        let _ = EndPaint(hwnd, &ps);
    }
}

unsafe fn draw_empty_page(dc: HDC, a: &App, t: &Theme) {
    let Some(tab) = a.active_tab().filter(|t| t.controller.is_none()) else { return };
    let page = a.layout().page();
    match CANVAS.get().filter(|_| tab.url.is_empty()) {
        Some(p) => drop(p.draw(|c, s| c.picture(s, page.y as usize))),
        None => fill(dc, to_rect(page), t.field),
    }
    let text = match &tab.error {
        Some(e) => e.as_str(),
        None if tab.url.is_empty() => return draw_new_tab(dc, a, t),
        None => "Loading\u{2026}",
    };
    let r = Rect { x: page.x + 20, y: page.y + page.h / 3, w: page.w - 40, h: page.h / 2 };
    label(dc, text, r, a.fonts.text, t.dim, DT_CENTER | DT_WORDBREAK);
}

unsafe fn draw_new_tab(dc: HDC, a: &App, t: &Theme) {
    let l = a.layout();
    let center = DT_CENTER | DT_VCENTER | DT_SINGLELINE;

    let logo = l.logo();
    let name = "Light Browser";
    let (mark, gap) = (l.px(56), l.px(18));
    let mut size = SIZE::default();
    let old = SelectObject(dc, a.fonts.title.into());
    let _ = GetTextExtentPoint32W(dc, &name.encode_utf16().collect::<Vec<_>>(), &mut size);
    SelectObject(dc, old);
    let x = (l.width - mark - gap - size.cx) / 2;
    let badge = Rect { x, y: logo.y + (logo.h - mark) / 2, w: mark, h: mark };
    if let Some(p) = CANVAS.get() {
        p.pane(l.panel(mark + gap + size.cx), l.px(30), p.look.panel, true, false);
    }
    LOGO.with(|i| {
        if let Some(i) = i {
            i.draw(dc, badge);
        }
    });
    label(dc, name, Rect { x: x + mark + gap, w: size.cx + l.px(4), ..logo }, a.fonts.title, t.text, DT_VCENTER | DT_SINGLELINE);

    // Letters for sites whose logo is not known yet.
    const COLORS: [u32; 6] = [0x3b7ddd, 0x2e8b57, 0xb0503c, 0x8a55c7, 0xa87412, 0x24858f];
    for (i, s) in a.shortcuts.iter().enumerate() {
        let r = l.shortcut(i);
        let hovered = a.hover == Some(Hit::Shortcut(i));
        if hovered {
            round(dc, Rect { x: r.x + l.px(4), w: r.w - l.px(8), ..r }, l.px(12), t.bar);
        }
        let d = l.px(48);
        let disc = Rect { x: r.x + (r.w - d) / 2, y: r.y + l.px(12), w: d, h: d };
        round(dc, disc, d / 2, if hovered { t.hover } else { t.bar });
        let inner = |s: i32| Rect { x: disc.x + (d - s) / 2, y: disc.y + (d - s) / 2, w: s, h: s };
        match a.icons.get(&s.site).and_then(Option::as_ref) {
            Some(icon) => icon.draw(dc, inner(l.px(24))),
            None => {
                let sum: usize = s.site.bytes().map(usize::from).sum();
                let c = inner(l.px(30));
                round(dc, c, c.h / 2, rgb(COLORS[sum % COLORS.len()]));
                let first: String = s.title.chars().take(1).flat_map(char::to_uppercase).collect();
                label(dc, &first, c, a.fonts.letter, rgb(0xffffff), center);
            }
        }
        let text = Rect { x: r.x + l.px(8), y: disc.y + d + l.px(8), w: r.w - l.px(16), h: l.px(22) };
        label(dc, &s.title, text, a.fonts.text, t.text, center | DT_END_ELLIPSIS);
    }
}

unsafe fn draw_chrome(dc: HDC, a: &App, t: &Theme) {
    let l = a.layout();
    let active = a.active_index();
    let center = DT_CENTER | DT_VCENTER | DT_SINGLELINE;
    let glass = CANVAS.get();
    if let Some(p) = glass {
        p.draw(|c, s| c.sheet(s, l.chrome_h() as usize, p.look.sheet));
    } else {
        fill(dc, RECT { left: 0, top: 0, right: l.width, bottom: l.strip_h() }, t.strip);
        fill(dc, RECT { left: 0, top: l.strip_h(), right: l.width, bottom: l.chrome_h() }, t.bar);
    }

    for (i, tab) in a.tabs.iter().enumerate() {
        let r = l.tab(i);
        let hovered = matches!(a.hover, Some(Hit::Tab(h) | Hit::TabClose(h)) if h == i);
        if i == active || hovered {
            let body = Rect { w: r.w - l.px(2), ..r };
            if glass.is_some() {
                // A piece of its own, not joined to the toolbar.
                round(dc, Rect { h: body.h - l.px(3), ..body }, l.px(12), if i == active { t.bar } else { t.hover });
            } else if i == active {
                round(dc, body, l.px(9), t.bar);
                // Square off the bottom so the tab joins the toolbar.
                fill(dc, to_rect(Rect { y: body.y + body.h - l.px(10), h: l.px(10), ..body }), t.bar);
            } else {
                round(dc, Rect { h: body.h - l.px(4), ..body }, l.px(8), t.hover);
            }
        } else if i + 1 != active && i + 1 != a.tabs.len() {
            // A thin line between two quiet tabs.
            fill(dc, to_rect(Rect { x: r.x + r.w - l.px(1), y: r.y + l.px(8), w: l.px(1), h: l.px(15) }), t.hover);
        }
        if tab.loading {
            fill(dc, to_rect(Rect { x: r.x + l.px(12), y: r.y + r.h - l.px(3), w: (r.w - l.px(26)).max(0), h: l.px(2) }), t.accent);
        }
        let close = l.tab_close(i, i == active);
        let pad = l.px(if r.w < l.px(50) { 4 } else { 12 });
        let end = close.map_or(r.x + r.w - l.px(6), |c| c.x);
        let mut start = r.x + pad;
        let mut draw_logo = |icon: &Icon| {
            let s = l.px(16);
            // Alone in a narrow tab, the logo goes in the middle.
            let x = if r.w < l.px(50) && close.is_none() { r.x + (r.w - s) / 2 } else { start };
            icon.draw(dc, Rect { x, y: r.y + (r.h - s) / 2, w: s, h: s });
            start = x + s + l.px(8);
        };
        if tab.url.is_empty() {
            // A new tab shows the browser's own logo.
            LOGO.with(|i| i.as_ref().map(&mut draw_logo));
        } else if let Some(icon) = icon_for(a, &tab.url) {
            draw_logo(icon);
        }
        // Robot (AI may use it), pin, tick (kept active), moon (asleep) or speaker (playing).
        let mark = match () {
            _ if tab.ai => "\u{E99A}",
            _ if tab.pinned => "\u{E718}",
            _ if tab.keep => "\u{E73E}",
            _ if tab.asleep() => "\u{E708}",
            _ if tab.audio => "\u{E767}",
            _ => "",
        };
        if !mark.is_empty() && r.w > l.px(70) {
            let color = if tab.ai || (tab.keep && !tab.pinned) { t.accent } else { t.dim };
            label(dc, mark, Rect { x: start, w: l.px(12), ..r }, a.fonts.small_icon, color, center);
            start += l.px(16);
        }
        let color = match () {
            _ if i == active => t.text,
            _ if tab.asleep() || tab.stage == sleep::Stage::Frozen => t.faint,
            _ => t.dim,
        };
        label(
            dc, tab.label(), Rect { x: start, w: end - start, ..r }, a.fonts.text, color,
            DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        if let Some(c) = close {
            if a.hover == Some(Hit::TabClose(i)) {
                round(dc, c, c.h / 2, if i == active { t.hover } else { t.bar });
            }
            label(dc, "\u{E711}", c, a.fonts.small_icon, t.text, center);
        }
    }

    let tab = a.active_tab();
    let loading = tab.is_some_and(|t| t.loading);
    let buttons = [
        (l.new_tab(), Hit::NewTab, "\u{E710}", true),
        (l.back(), Hit::Back, "\u{E72B}", tab.is_some_and(|t| t.can_back())),
        (l.forward(), Hit::Forward, "\u{E72A}", tab.is_some_and(|t| t.can_forward())),
        (l.reload(), Hit::Reload, if loading { "\u{E711}" } else { "\u{E72C}" }, tab.is_some_and(|t| !t.url.is_empty())),
        (l.downloads(), Hit::Downloads, "\u{E896}", true),
        (l.menu(), Hit::Menu, "\u{E712}", true),
    ];
    for (r, hit, glyph, enabled) in buttons {
        if enabled && a.hover == Some(hit) {
            round(dc, r, r.h / 2, t.hover);
        }
        let color = match () {
            _ if !enabled => if glass.is_some() { t.faint } else { t.hover },
            _ => t.text,
        };
        label(dc, glyph, r, a.fonts.icon, color, center);
    }
    if a.updater.ready.is_some() {
        // A dot on the menu: a new version waits there.
        let (r, s) = (l.menu(), l.px(8));
        round(dc, Rect { x: r.x + r.w - s - l.px(3), y: r.y + l.px(4), w: s, h: s }, s / 2, t.accent);
    }
    if a.hover == Some(Hit::Ram) {
        round(dc, l.ram(), l.ram().h / 2, t.hover);
    }
    label(dc, &format!("{} MB", a.ram_mb), l.ram(), a.fonts.text, t.dim, center);

    if let Some(r) = l.keep() {
        // Outlined while off, filled while on.
        let on = tab.is_some_and(|t| t.keep);
        let hovered = a.hover == Some(Hit::Keep);
        let (back, text) = match () {
            _ if on => (t.accent, t.field),
            _ if hovered => (t.hover, t.text),
            _ => (t.bar, t.text),
        };
        round(dc, r, r.h / 2, back);
        if !on || hovered {
            shape(dc, r, r.h / 2, if on { t.text } else { t.dim }, Some(l.px(1)));
        }
        label(dc, "Keep active", r, a.fonts.text, text, center);
    }

    let field = l.address();
    let well = glass.and_then(|p| p.pane(field, field.h / 2, p.look.well, false, true));
    if well.is_none() {
        round(dc, field, field.h / 2, t.field);
    }
    if set_well(well) {
        let _ = InvalidateRect(Some(a.edit), None, true);
    }
    if GetFocus() == a.edit {
        shape(dc, field, field.h / 2, t.accent, Some(l.px(2)));
    }
    let url = tab.map_or("", |t| t.url.as_str());
    let symbol = match () {
        _ if url.is_empty() => "\u{E721}",
        _ if url.starts_with("https://") => "\u{E72E}",
        _ => "\u{E946}",
    };
    label(dc, symbol, l.address_icon(), a.fonts.icon, t.dim, center);
    if crate::store::is_web(url) && !url.starts_with(crate::internal::ORIGIN) {
        let r = l.star();
        if a.hover == Some(Hit::Star) {
            round(dc, r, r.h / 2, t.hover);
        }
        let (glyph, color) = if a.starred { ("\u{E735}", t.accent) } else { ("\u{E734}", t.dim) };
        label(dc, glyph, r, a.fonts.icon, color, center);
    }

    if let (Some(r), Some(id)) = (l.install(), crate::extensions::store_id(url)) {
        let hovered = a.hover == Some(Hit::Install);
        let (text, fresh) = match () {
            _ if a.getting.is_some() => ("Getting it\u{2026}", false),
            _ if a.extensions.iter().any(|e| e.info.id == id) => ("Installed", false),
            _ => ("Install extension", true),
        };
        round(dc, r, r.h / 2, if fresh { t.accent } else if hovered { t.hover } else { t.bar });
        if fresh && hovered {
            shape(dc, r, r.h / 2, t.text, Some(l.px(1)));
        }
        label(dc, text, r, a.fonts.text, if fresh { t.field } else { t.text }, center);
    }

    let quick = l.quick(&a.quick);
    // One shape behind the extensions, so their place is clear even with none installed.
    if let (Some(first), Some(last)) = (quick.get(crate::EXTENSIONS), quick.last()) {
        round(dc, Rect { w: last.x + last.w - first.x, ..*first }, first.h / 2, t.field);
    }
    for (i, r) in quick.into_iter().enumerate() {
        if a.hover == Some(Hit::Quick(i)) {
            round(dc, r, r.h / 2, t.hover);
        }
        if let Some((symbol, _)) = crate::QUICK.get(i) {
            label(dc, symbol, r, a.fonts.icon, t.accent, center);
        } else if let Some(e) = a.shown_extensions().nth(i - crate::QUICK.len()) {
            let s = l.px(18);
            match &e.icon {
                Some(icon) => icon.draw(dc, Rect { x: r.x + (r.w - s) / 2, y: r.y + (r.h - s) / 2, w: s, h: s }),
                None => {
                    let first: String = e.info.name.chars().take(1).flat_map(char::to_uppercase).collect();
                    label(dc, &first, r, a.fonts.letter, t.text, center);
                }
            }
        }
    }
    let zoomed = IsZoomed(a.hwnd).as_bool();
    for (r, hit, glyph) in [
        (l.minimize(), Hit::Minimize, "\u{E921}"),
        (l.maximize(), Hit::Maximize, if zoomed { "\u{E923}" } else { "\u{E922}" }),
        (l.close(), Hit::Close, "\u{E8BB}"),
    ] {
        let hovered = a.hover == Some(hit);
        if hovered {
            match glass {
                Some(_) if hit != Hit::Close => round(dc, r, 0, t.hover),
                _ => fill(dc, to_rect(r), if hit == Hit::Close { rgb(0xc42b1c) } else { t.hover }),
            }
        }
        label(dc, glyph, r, a.fonts.small_icon, if hovered && hit == Hit::Close { rgb(0xffffff) } else { t.text }, center);
    }
}
