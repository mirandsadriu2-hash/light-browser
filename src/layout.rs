//! Where everything in the window goes, in physical pixels. No Windows calls here.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Tab(usize),
    TabClose(usize),
    /// The "Keep active" button, for the tab on screen.
    Keep,
    NewTab,
    Back,
    Forward,
    Reload,
    Address,
    Ram,
    Star,
    /// Install the extension this store page is about.
    Install,
    Downloads,
    Menu,
    Minimize,
    Maximize,
    Close,
    /// A site on the new tab page.
    Shortcut(usize),
    /// A quick access button beside the address field.
    Quick(usize),
}

#[derive(Clone, Copy, Debug)]
pub struct Layout {
    pub dpi: i32,
    pub width: i32,
    pub height: i32,
    pub tabs: usize,
    /// Page fullscreen or F11: only the page is shown.
    pub fullscreen: bool,
    /// Sites on the new tab page; 0 when a website is showing.
    pub shortcuts: usize,
    /// The page is about an extension, so there is an install button.
    pub install: bool,
}

impl Layout {
    pub fn px(&self, v: i32) -> i32 {
        v * self.dpi / 96
    }
    pub fn strip_h(&self) -> i32 {
        self.px(40)
    }
    pub fn chrome_h(&self) -> i32 {
        if self.fullscreen { 0 } else { self.strip_h() + self.px(44) }
    }

    fn tab_w(&self) -> i32 {
        // Leaves the new-tab button and a strip of empty space to drag the window by.
        let room = (self.minimize().x - self.px(8 + 34 + 36)).max(1);
        (room / self.tabs.max(1) as i32).min(self.px(220)).max(1)
    }
    pub fn tab(&self, i: usize) -> Rect {
        let w = self.tab_w();
        Rect { x: self.px(8) + w * i as i32, y: self.px(6), w, h: self.strip_h() - self.px(6) }
    }
    /// Narrow tabs only show a close button when active, so a click still selects them.
    pub fn tab_close(&self, i: usize, active: bool) -> Option<Rect> {
        let t = self.tab(i);
        let s = self.px(20);
        if t.w < self.px(40) || (!active && t.w < self.px(90)) {
            return None;
        }
        Some(Rect { x: t.x + t.w - s - self.px(6), y: t.y + (t.h - s) / 2, w: s, h: s })
    }
    pub fn new_tab(&self) -> Rect {
        let s = self.px(28);
        let x = self.px(8) + self.tab_w() * self.tabs as i32 + self.px(4);
        Rect { x, y: self.px(9), w: s, h: s }
    }

    /// The window's own buttons, `n` from the right.
    fn caption(&self, n: i32) -> Rect {
        let w = self.px(46);
        Rect { x: self.width - w * n, y: 0, w, h: self.strip_h() }
    }
    pub fn close(&self) -> Rect {
        self.caption(1)
    }
    pub fn maximize(&self) -> Rect {
        self.caption(2)
    }
    pub fn minimize(&self) -> Rect {
        self.caption(3)
    }

    fn button(&self, x: i32) -> Rect {
        Rect { x, y: self.strip_h() + self.px(6), w: self.px(32), h: self.px(32) }
    }
    pub fn back(&self) -> Rect {
        self.button(self.px(8))
    }
    pub fn forward(&self) -> Rect {
        self.button(self.px(42))
    }
    pub fn reload(&self) -> Rect {
        self.button(self.px(76))
    }
    pub fn menu(&self) -> Rect {
        self.button(self.width - self.px(40))
    }
    pub fn downloads(&self) -> Rect {
        self.button(self.width - self.px(74))
    }
    /// Inside the address field, at its end.
    pub fn star(&self) -> Rect {
        let a = self.address();
        Rect { x: a.x + a.w - self.px(32), y: a.y + self.px(3), w: self.px(28), h: self.px(28) }
    }
    /// Before the star, on store pages.
    pub fn install(&self) -> Option<Rect> {
        let s = self.star();
        let w = self.px(130);
        (self.install && self.address().w >= self.px(300)).then_some(Rect { x: s.x - w - self.px(2), w, ..s })
    }
    /// The RAM counter.
    pub fn ram(&self) -> Rect {
        Rect { w: self.px(64), ..self.button(self.width - self.px(74 + 66)) }
    }
    /// "Keep active" for the tab on screen. Left out when the address would get too short.
    pub fn keep(&self) -> Option<Rect> {
        let r = Rect { w: self.px(100), ..self.button(self.px(114)) };
        (self.ram().x - (r.x + r.w) >= self.px(260)).then_some(r)
    }
    pub fn address(&self) -> Rect {
        let x = self.keep().map_or(self.px(116), |k| k.x + k.w + self.px(8));
        let room = (self.ram().x - x - self.px(6)).max(0);
        // Long enough to read an address; the rest of the row belongs to the bookmarks.
        let w = if room < self.px(560) { room } else { (room * 36 / 100).clamp(self.px(360), self.px(620)) };        Rect { x, y: self.strip_h() + self.px(5), w, h: self.px(34) }
    }
    /// Search or lock symbol at the start of the address field.
    pub fn address_icon(&self) -> Rect {
        let a = self.address();
        Rect { x: a.x + self.px(10), w: self.px(20), ..a }
    }
    /// The text box inside the rounded address field.
    pub fn address_text(&self) -> Rect {
        let a = self.address();
        let h = self.px(20);
        let end = self.install().map_or(a.x + a.w - self.px(36), |r| r.x - self.px(6));
        let x = a.x + self.px(38);
        Rect { x, y: a.y + (a.h - h) / 2, w: (end - x).max(0), h }
    }
    /// The quick access buttons, given their widths, at the right end of the row. Those that do
    /// not fit are left out, last ones first.
    pub fn quick(&self, widths: &[i32]) -> Vec<Rect> {
        let a = self.address();
        let gap = self.px(4);
        let (from, to) = (a.x + a.w + self.px(10), self.ram().x - self.px(6));
        let mut out: Vec<Rect> = Vec::new();
        let mut x = from;
        for w in widths {
            if x + w > to {
                break;
            }
            out.push(Rect { x, w: *w, ..self.button(0) });
            x += w + gap;
        }
        // Slide them together to the right.
        let shift = to - (x - gap);
        if !out.is_empty() {
            out.iter_mut().for_each(|r| r.x += shift);
        }
        out
    }
    pub fn page(&self) -> Rect {
        let y = self.chrome_h();
        Rect { x: 0, y, w: self.width, h: (self.height - y).max(0) }
    }

    /// The name and mark above the shortcuts.
    pub fn logo(&self) -> Rect {
        let p = self.page();
        let h = self.px(56);
        Rect { x: 0, y: p.y + (p.h * 20 / 100).min(self.px(170)), w: p.w, h }
    }
    pub fn shortcut(&self, i: usize) -> Rect {
        let (w, h) = (self.px(112), self.px(104));
        let fit = ((self.width - self.px(24)) / w).clamp(1, 6) as usize;
        let columns = fit.min(self.shortcuts.max(1));
        let row = i / columns;
        // The last row is centered too.
        let in_row = (self.shortcuts - row * columns).min(columns) as i32;
        let logo = self.logo();
        Rect {
            x: (self.width - in_row * w) / 2 + (i % columns) as i32 * w,
            y: logo.y + logo.h + self.px(40) + row as i32 * h,
            w,
            h,
        }
    }

    /// Behind the name and the shortcuts, when there is a picture. `name` is the name's width.
    pub fn panel(&self, name: i32) -> Rect {
        let (logo, page) = (self.logo(), self.page());
        let (mut left, mut right) = ((self.width - name) / 2, (self.width + name) / 2);
        let mut bottom = logo.y + logo.h;
        for r in (0..self.shortcuts).map(|i| self.shortcut(i)) {
            left = left.min(r.x);
            right = right.max(r.x + r.w);
            bottom = bottom.max(r.y + r.h);
        }
        let (side, end) = (self.px(8), self.px(26));
        let x = (left - end).max(side);
        let y = (logo.y - end).max(page.y + side);
        let bottom = (bottom + self.px(18)).min(page.y + page.h - side);
        Rect { x, y, w: (right + end).min(self.width - side) - x, h: bottom - y }
    }

    pub fn hit(&self, x: i32, y: i32, active: usize, quick: &[i32]) -> Option<Hit> {
        if self.fullscreen {
            return None;
        }
        for i in 0..self.tabs {
            if self.tab_close(i, i == active).is_some_and(|r| r.contains(x, y)) {
                return Some(Hit::TabClose(i));
            }
            if self.tab(i).contains(x, y) {
                return Some(Hit::Tab(i));
            }
        }
        if self.install().is_some_and(|r| r.contains(x, y)) {
            return Some(Hit::Install);
        }
        [
            (self.new_tab(), Hit::NewTab),
            (self.back(), Hit::Back),
            (self.forward(), Hit::Forward),
            (self.reload(), Hit::Reload),
            (self.star(), Hit::Star),
            (self.address(), Hit::Address),
            (self.ram(), Hit::Ram),
            (self.downloads(), Hit::Downloads),
            (self.menu(), Hit::Menu),
            (self.minimize(), Hit::Minimize),
            (self.maximize(), Hit::Maximize),
            (self.close(), Hit::Close),
        ]
        .into_iter()
        .find(|(r, _)| r.contains(x, y))
        .map(|(_, h)| h)
        .or_else(|| self.keep().filter(|r| r.contains(x, y)).map(|_| Hit::Keep))
        .or_else(|| {
            self.quick(quick).iter().position(|r| r.contains(x, y)).map(Hit::Quick)
        })
        .or_else(|| (0..self.shortcuts).find(|&i| self.shortcut(i).contains(x, y)).map(Hit::Shortcut))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(tabs: usize, dpi: i32) -> Layout {
        Layout { dpi, width: 1200, height: 800, tabs, fullscreen: false, shortcuts: 0, install: false }
    }

    #[test]
    fn all_tabs_and_new_tab_button_fit() {
        for dpi in [96, 144, 192] {
            for n in [1, 5, 20, 100] {
                let l = l(n, dpi);
                let plus = l.new_tab();
                assert!(l.tab(n - 1).x + l.tab(n - 1).w <= plus.x);
                assert!(plus.x + plus.w + l.px(30) <= l.minimize().x, "{n} tabs at {dpi}: no room to drag");
            }
        }
    }

    #[test]
    fn hit_testing_matches_drawing() {
        let l = l(3, 96);
        let mid = |r: Rect| (r.x + r.w / 2, r.y + r.h / 2);
        let (x, y) = mid(l.tab(1));
        assert_eq!(l.hit(x, y, 0, &[]), Some(Hit::Tab(1)));
        let (x, y) = mid(l.tab_close(2, false).unwrap());
        assert_eq!(l.hit(x, y, 0, &[]), Some(Hit::TabClose(2)));
        let (x, y) = mid(l.new_tab());
        assert_eq!(l.hit(x, y, 0, &[]), Some(Hit::NewTab));
        let (x, y) = mid(l.downloads());
        assert_eq!(l.hit(x, y, 0, &[]), Some(Hit::Downloads));
        assert_eq!(l.hit(l.width - 1, 0, 0, &[]), Some(Hit::Close), "the screen corner closes a maximized window");
        assert_eq!(l.hit(l.minimize().x - 10, 10, 0, &[]), None);
        let (x, y) = mid(l.ram());
        assert_eq!(l.hit(x, y, 0, &[]), Some(Hit::Ram));
    }

    #[test]
    fn quick_buttons_do_not_overlap() {
        for (width, dpi) in [(2560, 96), (1264, 96), (1264, 144), (700, 96), (420, 96)] {
            let l = Layout { width, ..l(2, dpi) };
            let widths = [l.px(110); 3];
            let rects = l.quick(&widths);
            let a = l.address();
            assert!(a.w >= l.px(100), "{width}: address too short");
            if let Some(k) = l.keep() {
                assert!(k.x >= l.reload().x + l.reload().w && k.x + k.w <= a.x, "{width} {dpi}");
                assert_eq!(l.hit(k.x + 5, k.y + 5, 0, &widths), Some(Hit::Keep));
            }
            assert_eq!(l.keep().is_some(), width > 420);
            let mut end = a.x + a.w;
            for (i, r) in rects.iter().enumerate() {
                assert!(r.x >= end && r.x + r.w <= l.ram().x, "{width} {dpi}");
                end = r.x + r.w;
                assert_eq!(l.hit(r.x + 5, r.y + 5, 0, &widths), Some(Hit::Quick(i)));
            }
            assert!(rects.len() == 3 || width < 1264 || dpi > 96);
            if let Some(r) = rects.last() {
                assert_eq!(r.x + r.w, l.ram().x - l.px(6), "flush with the RAM counter");
            }
        }        // A big screen must not stretch the address field.
        let big = Layout { width: 2560, ..l(2, 96) };
        assert!(big.address().w <= 620);
        let s = big.star();
        assert_eq!(big.hit(s.x + 5, s.y + 5, 0, &[]), Some(Hit::Star));
        let store = Layout { install: true, ..big };
        let r = store.install().unwrap();
        assert!(store.address_text().x + store.address_text().w <= r.x && r.x + r.w <= store.star().x);
        assert_eq!(store.hit(r.x + 5, r.y + 5, 0, &[]), Some(Hit::Install));
        assert!(Layout { width: 420, ..store }.install().is_none());
    }

    #[test]
    fn shortcuts_stay_inside_and_apart() {
        for (width, n) in [(1200, 12), (1200, 8), (420, 12), (1200, 1)] {
            let l = Layout { width, shortcuts: n, ..l(1, 96) };
            for i in 0..n {
                let r = l.shortcut(i);
                assert!(r.x >= 0 && r.x + r.w <= width);
                assert_eq!(l.hit(r.x + r.w / 2, r.y + r.h / 2, 0, &[]), Some(Hit::Shortcut(i)));
                let p = l.panel(300);
                assert!(p.x > 0 && p.x + p.w < width && p.y > l.chrome_h() && p.y + p.h < l.height);
                assert!(p.x <= r.x.max(8) && p.contains(r.x + r.w / 2, r.y));
            }
        }
    }

    #[test]
    fn narrow_background_tabs_have_no_close_button() {
        let l = l(20, 96);
        assert!(l.tab_close(3, false).is_none());
        assert!(l.tab_close(3, true).is_some());
    }

    #[test]
    fn fullscreen_gives_the_page_everything() {
        let mut l = l(3, 96);
        l.fullscreen = true;
        assert_eq!(l.page(), Rect { x: 0, y: 0, w: 1200, h: 800 });
        assert_eq!(l.hit(10, 10, 0, &[]), None);
    }
}
