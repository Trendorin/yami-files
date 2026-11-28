// Мышь в окне файлов: щелчки по зонам, двойной щелчок, выделение рамкой, перетаскивание файлов
// внутри окна и наружу (wl_data_device), прокрутка, изменение ширины панелей.

use crate::app::*;
use crate::act::Act;
use crate::draw;
use crate::fm::{Cmd, Dlg, Focus};
use crate::gfx::{Canvas, R};
use crate::ui::Cur;
use smithay_client_toolkit::{
    seat::pointer::{PointerEvent, PointerEventKind},
    shell::WaylandSurface,
    shm::slot::SlotPool,
};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use wayland_client::protocol::{wl_data_device_manager::DndAction, wl_shm};

impl App {
    // ── мышь ───────────────────────────────────────────────────────────────
    pub(crate) fn pane_at(&self, x: f64, y: f64) -> Option<usize> {
        let l = draw::lay(&self.fm, self.w, self.h);
        l.panes.iter().position(|r| r.contains(x, y))
    }

    pub(crate) fn on_pointer(&mut self, e: &PointerEvent) {
        let (x, y) = e.position;
        match e.kind {
            PointerEventKind::Enter { serial } => {
                self.enter_serial = serial;
                self.cursor_now = None;
                self.ptr = Some((x, y));
                self.dirty = true;
            }
            PointerEventKind::Leave { .. } => {
                self.ptr = None;
                self.dirty = true;
            }
            PointerEventKind::Motion { .. } => {
                let before = self.ptr.and_then(|p| self.zone_at(p.0, p.1));
                self.ptr = Some((x, y));
                if self.press.is_some() {
                    self.on_drag(x, y);
                    return;
                }
                let after = self.zone_at(x, y);
                self.set_cursor(after.as_ref().map(|z| z.cur).unwrap_or(Cur::Default));
                if before.as_ref().map(|z| (&z.act, z.r)) != after.as_ref().map(|z| (&z.act, z.r)) {
                    self.dirty = true;
                    if let Some(z) = after {
                        self.on_hover(&z.act);
                    }
                }
            }
            PointerEventKind::Press { button, serial, .. } => {
                self.serial = serial;
                self.ptr = Some((x, y));
                self.dirty = true;
                let z = self.zone_at(x, y);
                let Some(z) = z else { return };
                match button {
                    0x113 => {
                        self.fm.back();
                        self.after_input();
                        return;
                    }
                    0x114 => {
                        self.fm.forward();
                        self.after_input();
                        return;
                    }
                    _ => {}
                }
                let ctrl = self.mods.ctrl;
                let base = self.fm.v().sel.clone();
                let scroll0 = match &z.act {
                    Act::Bar(p) => self.fm.pane(*p).map(|v| v.scroll).unwrap_or(0.0),
                    _ => 0.0,
                };
                self.press = Some(Press { act: z.act.clone(), button, x, y, moved: false, serial, base, ctrl, scroll0 });
                self.on_press(&z.act, button, x, y);
                self.after_input();
            }
            PointerEventKind::Release { button, .. } => {
                let p = self.press.take();
                self.dirty = true;
                let Some(p) = p else { return };
                if p.button != button {
                    return;
                }
                if let Act::Bg(pi) = p.act {
                    if let Some(v) = self.fm.pane_m(pi) {
                        v.band = None;
                    }
                    if p.moved {
                        self.after_input();
                        return;
                    }
                }
                // протянули выделение в поле — это не щелчок
                if p.moved && (matches!(p.act, Act::Bar(_) | Act::SZoom | Act::Item(..) | Act::Drag) || App::is_field(&p.act)) {
                    self.after_input();
                    return;
                }
                // место отпустили в другой щели — переставить
                if let (Act::Place(_), Some((from, py))) = (&p.act, self.fm.side_drag.take()) {
                    if p.moved {
                        let l = draw::lay(&self.fm, self.w, self.h);
                        if let Some(sr) = l.side {
                            let slot = draw::side_slot(&self.fm, draw::side_top(&self.fm, sr), py);
                            if slot != from && slot != from + 1 {
                                self.fm.move_place(from, if slot > from { slot - 1 } else { slot });
                            }
                        }
                        self.after_input();
                        return;
                    }
                }
                let z = self.zone_at(x, y);
                if z.as_ref().map(|z| z.act == p.act).unwrap_or(false) {
                    let double = matches!(&self.last_click, Some((a, t)) if *a == p.act && t.elapsed() < Duration::from_millis(400));
                    self.last_click = Some((p.act.clone(), Instant::now()));
                    self.on_click(p.act, button, x, y, double);
                }
                self.after_input();
            }
            PointerEventKind::Axis { vertical, .. } => {
                let d = if vertical.discrete != 0 { vertical.discrete as f64 } else if vertical.value120 != 0 { vertical.value120 as f64 / 120.0 } else { vertical.absolute / 15.0 };
                if d.abs() < 0.01 {
                    return;
                }
                self.on_wheel(x, y, d);
                self.after_input();
            }
        }
    }

    pub(crate) fn on_hover(&mut self, a: &Act) {
        let Some(m) = self.fm.menu.as_mut() else { return };
        match a {
            Act::MItem(i) => {
                m.hover = Some(*i);
                let has_sub = m.items.get(*i).map(|it| !it.sub.is_empty()).unwrap_or(false);
                if has_sub {
                    if m.sub.map(|s| s.0) != Some(*i) {
                        m.sub = Some((*i, Instant::now()));
                        m.sub_hover = None;
                    }
                } else {
                    m.sub = None;
                }
            }
            Act::MSub(j) => m.sub_hover = Some(*j),
            _ => {}
        }
    }

    pub(crate) fn on_press(&mut self, a: &Act, button: u32, x: f64, y: f64) {
        if button == 0x110 {
            let shift = self.mods.shift;
            self.field_mouse(a, x, FieldMouse::Press(shift));
        }
        let fm = &mut self.fm;
        // меню открыто: щелчок мимо закрывает
        if fm.menu.is_some() && !matches!(a, Act::MItem(_) | Act::MSub(_) | Act::Block) {
            fm.menu = None;
            if matches!(a, Act::MenuBg) {
                return;
            }
        }
        if button == 0x111 {
            // ПКМ
            let (xi, yi) = (x as i32, y as i32);
            match a {
                Act::Item(p, i) => {
                    fm.set_active(*p);
                    let path = fm.v().item(*i).map(|e| e.path.clone());
                    if let Some(path) = path {
                        if !fm.v().sel.contains(&path) {
                            fm.select_only(*i);
                        }
                        fm.vm().cur = Some(*i);
                    }
                    let items = crate::menus::for_items(fm);
                    crate::menus::open(fm, items, xi, yi, "");
                }
                Act::Bg(p) => {
                    fm.set_active(*p);
                    fm.vm().sel.clear();
                    let items = crate::menus::for_bg(fm);
                    crate::menus::open(fm, items, xi, yi, "");
                }
                Act::Place(i) => {
                    let items = crate::menus::for_place(fm, *i);
                    let title = fm.side.get(*i).map(|p| if p.user { p.name.clone() } else { crate::i18n::tr(&p.name).to_string() }).unwrap_or_default();
                    crate::menus::open(fm, items, xi, yi, &title);
                }
                Act::Dev(i) => {
                    let items = crate::menus::for_dev(fm, *i);
                    let title = fm.devs.get(*i).map(|d| d.title()).unwrap_or_default();
                    crate::menus::open(fm, items, xi, yi, &title);
                }
                Act::Side | Act::Section(_) => {
                    let items = crate::menus::for_side(fm);
                    crate::menus::open(fm, items, xi, yi, "");
                }
                _ => {}
            }
            return;
        }
        if button == 0x112 {
            if let Act::Item(p, i) = a {
                fm.set_active(*p);
                if let Some(e) = fm.v().item(*i).cloned() {
                    if e.dir {
                        let keep = fm.tab;
                        fm.open_tab(e.path);
                        fm.tab = keep;
                    }
                }
            }
            // средняя по месту или подключённому устройству — вкладка рядом
            let path = match a {
                Act::Place(i) => fm.side.get(*i).map(|p| p.path.clone()),
                Act::Dev(i) => fm.devs.get(*i).and_then(|d| d.mount.clone()),
                _ => None,
            };
            if let Some(p) = path {
                fm.run(Cmd::TabAt(p));
            }
            return;
        }
        if button != 0x110 {
            return;
        }
        // поле ввода теряет фокус, если щёлкнули мимо
        if !matches!(a, Act::PathField | Act::PathBar) && fm.focus == Focus::Path {
            fm.focus = Focus::Content;
        }
        if !matches!(a, Act::FilterField | Act::FilterClear) && fm.focus == Focus::Filter && fm.filter_f.text.is_empty() {
            fm.focus = Focus::Content;
        }
        if let Some(p) = &mut fm.pick {
            p.name_focus = matches!(a, Act::PickName);
        }
        if fm.v().rename.is_some() && !matches!(a, Act::Block | Act::RenameField) {
            fm.finish_rename();
        }
        match a {
            Act::Item(p, i) => {
                fm.set_active(*p);
                fm.focus = Focus::Content;
                let path = fm.v().item(*i).map(|e| e.path.clone());
                let (ctrl, shift) = (self.mods.ctrl, self.mods.shift);
                // уже выделенное без модификаторов — выделение сохраняем до отпускания (для перетаскивания)
                if path.as_ref().map(|p| fm.v().sel.contains(p)).unwrap_or(false) && !ctrl && !shift {
                    fm.vm().cur = Some(*i);
                } else {
                    fm.click_item(*i, ctrl, shift);
                }
            }
            Act::Bg(p) => {
                fm.set_active(*p);
                fm.focus = Focus::Content;
                if !self.mods.ctrl {
                    fm.vm().sel.clear();
                }
            }
            Act::Drag => {
                // двойной щелчок по пустой панели — развернуть; иначе тащим окно
            }
            Act::SZoom => self.slide_zoom(x),
            _ => {}
        }
    }

    pub(crate) fn slide_zoom(&mut self, x: f64) {
        let w = self.w;
        let r = R::new((w - 560) / 2 + 18, 0, (560 - 52) / 2, 10);
        let k = ((x - r.x as f64) / r.w as f64).clamp(0.0, 1.0);
        self.fm.cfg.zoom = (k * 4.0).round() as i32;
    }

    pub(crate) fn on_drag(&mut self, x: f64, y: f64) {
        // протяжка в поле ввода: выделение от места щелчка, без порога сдвига
        if let Some(p) = self.press.as_mut().filter(|p| p.button == 0x110 && App::is_field(&p.act)) {
            if (x - p.x).abs() > 2.0 {
                p.moved = true;
            }
            let a = p.act.clone();
            self.field_mouse(&a, x, FieldMouse::Drag);
            return;
        }
        let Some(p) = self.press.as_mut() else { return };
        if (x - p.x).abs() + (y - p.y).abs() > 5.0 {
            p.moved = true;
        }
        if !p.moved {
            return;
        }
        let act = p.act.clone();
        let (px, py, ctrl, scroll0) = (p.x, p.y, p.ctrl, p.scroll0);
        let serial = p.serial;
        match act {
            Act::Bg(pi) if p.button == 0x110 => {
                let base = p.base.clone();
                let Some(v) = self.fm.pane_m(pi) else { return };
                let s = v.scroll as f64;
                let start = match v.band {
                    Some((x0, y0, _, _)) => (x0, y0),
                    None => (px, py + s),
                };
                v.band = Some((start.0, start.1, x, y + s));
                self.fm.set_active(pi);
                let tab = self.fm.tab;
                let saved = self.fm.tabs[tab].active;
                self.fm.tabs[tab].active = pi;
                self.fm.band_select(ctrl, &base);
                self.fm.tabs[tab].active = saved;
                // у края — прокручиваем
                let g = self.fm.pane(pi).map(|v| v.geo.get()).unwrap_or_default();
                let ms = self.fm.pane(pi).map(|v| draw::max_scroll(&self.fm, v)).unwrap_or(0.0);
                if let Some(v) = self.fm.pane_m(pi) {
                    if y < (g.area.y + 10) as f64 {
                        v.target = (v.target - 18.0).max(0.0);
                    } else if y > (g.area.bottom() - 10) as f64 {
                        v.target = (v.target + 18.0).min(ms);
                    }
                }
                self.dirty = true;
            }
            Act::Bar(pi) => {
                let Some(v) = self.fm.pane(pi) else { return };
                let g = v.geo.get();
                let ch = draw::content_h(&self.fm, v, &g) as f32;
                let ms = draw::max_scroll(&self.fm, v);
                let k = ch / g.area.h.max(1) as f32;
                let Some(v) = self.fm.pane_m(pi) else { return };
                v.target = (scroll0 + (y - py) as f32 * k).clamp(0.0, ms);
                v.scroll = v.target;
                self.dirty = true;
            }
            Act::SZoom => {
                self.slide_zoom(x);
                self.dirty = true;
            }
            Act::Drag => {
                self.press = None;
                if let Some(s) = &self.seat_obj {
                    self.window.move_(s, serial);
                }
            }
            // место тянут вдоль панели: переставить (левой; в окне выбора файлов — тоже можно)
            Act::Place(i) if p.button == 0x110 => {
                self.fm.side_drag = Some((i, y));
                self.dirty = true;
            }
            Act::Item(pi, i) if self.drag_src.is_none() => {
                let paths: Vec<PathBuf> = {
                    let v = self.fm.pane(pi);
                    let mut s: Vec<PathBuf> = v.map(|v| v.selected().iter().map(|e| e.path.clone()).collect()).unwrap_or_default();
                    if s.is_empty() {
                        if let Some(e) = v.and_then(|v| v.item(i)) {
                            s.push(e.path.clone());
                        }
                    }
                    s
                };
                if !paths.is_empty() && !self.fm.pane(pi).map(|v| v.trash).unwrap_or(false) {
                    self.start_drag(paths, serial);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn start_drag(&mut self, paths: Vec<PathBuf>, serial: u32) {
        let (Some(ddm), Some(dev)) = (&self.ddm, &self.ddev) else { return };
        let src = ddm.create_drag_and_drop_source(&self.qh, ["text/uri-list", "x-special/gnome-copied-files", "text/plain;charset=utf-8"], DndAction::Copy | DndAction::Move | DndAction::Ask);
        // значок перетаскивания: пиксельный файл и число
        let icon = self.compositor.create_surface(&self.qh);
        let (iw, ih) = (56, 56);
        if let Ok(mut pool) = SlotPool::new((iw * ih * 4) as usize, &self.shm) {
            if let Ok((buffer, bytes)) = pool.create_buffer(iw, ih, iw * 4, wl_shm::Format::Argb8888) {
                let buf: &mut [u32] = unsafe { std::slice::from_raw_parts_mut(bytes.as_mut_ptr() as *mut u32, bytes.len() / 4) };
                let mut cv = Canvas::new(buf, iw, ih);
                cv.clear(crate::theme::CLEAR);
                let t = self.fm.look.theme;
                let first = crate::fsx::Entry::from_path(&paths[0]);
                let kind = first.as_ref().map(|e| crate::mime::kind(e.mime)).unwrap_or(crate::mime::Kind::Other);
                if paths.len() > 1 {
                    crate::picons::draw(&mut cv, &t, kind, crate::picons::Special::None, 10, 2, 2, crate::picons::Look { dim: true, link: false, selected: false });
                }
                crate::picons::draw(&mut cv, &t, kind, crate::picons::Special::None, 4, 8, 2, crate::picons::Look { dim: false, link: false, selected: true });
                if paths.len() > 1 {
                    let n = paths.len().to_string();
                    let nw = self.fonts.width(crate::font::PX, &n) + 8;
                    let br = R::new(iw - nw - 2, ih - 20, nw, 18);
                    cv.pxbox(br, &yami_px::gfx::BoxStyle::new(t.red, crate::theme::CLEAR));
                    cv.text_center(&mut self.fonts, crate::font::PX, br, &n, t.on_accent);
                }
                let _ = buffer.attach_to(&icon);
                icon.damage_buffer(0, 0, iw, ih);
            }
            src.start_drag(dev, self.window.wl_surface(), Some(&icon), serial);
            icon.commit();
            self.drag_icon = Some((icon, pool));
        } else {
            src.start_drag(dev, self.window.wl_surface(), None, serial);
        }
        self.drag_src = Some(src);
        self.drag_paths = paths;
        self.press = None;
    }

    pub(crate) fn on_wheel(&mut self, x: f64, y: f64, d: f64) {
        if self.fm.menu.is_some() {
            return;
        }
        if self.mods.ctrl {
            self.fm.run(Cmd::Zoom(if d < 0.0 { 1 } else { -1 }));
            return;
        }
        if let Some((Dlg::OpenWith { scroll, .. }, _)) = &mut self.fm.dlg {
            *scroll = (*scroll + (d * 60.0) as i32).max(0);
            return;
        }
        if self.fm.dlg.is_some() {
            return;
        }
        // боковая панель длиннее окна — листается колесом
        let l = draw::lay(&self.fm, self.w, self.h);
        if let Some(sr) = l.side.filter(|r| r.contains(x, y)) {
            let max = (self.fm.side_h.get() - sr.h).max(0);
            self.fm.side_scroll = (self.fm.side_scroll + (d * 40.0) as i32).clamp(0, max);
            return;
        }
        let Some(pi) = self.pane_at(x, y) else { return };
        let Some(v) = self.fm.pane(pi) else { return };
        let g = v.geo.get();
        let ms = draw::max_scroll(&self.fm, v);
        let step = if self.fm.mode() == crate::fm::Mode::Grid { g.ch as f32 * 0.75 } else { g.ch as f32 * 3.0 };
        let Some(v) = self.fm.pane_m(pi) else { return };
        v.target = (v.target + d as f32 * step).clamp(0.0, ms);
    }

    pub(crate) fn on_click(&mut self, a: Act, button: u32, x: f64, y: f64, double: bool) {
        if button != 0x110 {
            return;
        }
        if double && self.field_mouse(&a, x, FieldMouse::Double) {
            return;
        }
        if let Act::DlgCopy(s) = &a {
            self.set_clip_text(s.clone());
            self.fm.toast(crate::i18n::tr("скопировано"));
            return;
        }
        let fm = &mut self.fm;
        match a {
            Act::Back => fm.back(),
            Act::Fwd => fm.forward(),
            Act::Up => fm.up(),
            Act::PathBar => fm.edit_path(),
            Act::Crumb(p) => fm.go(p),
            Act::Place(i) => {
                if let Some(p) = fm.side.get(i).map(|p| p.path.clone()) {
                    fm.go_place(p);
                }
            }
            Act::Section(k) => {
                let c = &mut fm.cfg.collapsed;
                match c.iter().position(|x| x == k) {
                    Some(i) => {
                        c.remove(i);
                    }
                    None => c.push(k.to_string()),
                }
                fm.side_scroll = 0;
            }
            Act::Dev(i) => match fm.devs.get(i).map(|d| (d.mount.clone(), d.key())) {
                Some((Some(m), _)) => fm.go(m),
                Some((None, k)) => fm.run(Cmd::Mount(k)),
                None => {}
            },
            Act::Eject(i) => {
                if let Some(k) = fm.devs.get(i).map(|d| d.key()) {
                    fm.run(Cmd::Unmount(k));
                }
            }
            Act::Connect => fm.run(Cmd::Connect(String::new())),
            Act::DlgFocus(n) => {
                if let Some((Dlg::Server { field, .. }, _)) = &mut fm.dlg {
                    *field = n;
                }
            }
            Act::Item(p, i) => {
                fm.set_active(p);
                let single = fm.cfg.single_click && !self.mods.ctrl && !self.mods.shift;
                if double || single {
                    fm.activate(i);
                } else if !self.mods.ctrl && !self.mods.shift {
                    fm.select_only(i);
                }
            }
            Act::Bg(_) => {}
            Act::ColSort(s) => fm.run(Cmd::Sort(s)),
            Act::Tab(i) => {
                fm.tab = i;
                fm.watch_dirty = true;
            }
            Act::TabClose(i) => fm.close_tab(i),
            Act::TabNew => fm.run(Cmd::NewTab),
            Act::ModeBtn(m) => fm.run(Cmd::Mode(m)),
            Act::SplitBtn => fm.run(Cmd::Split),
            Act::InfoBtn => fm.run(Cmd::Info),
            Act::MenuBtn => {
                if fm.menu.take().is_none() {
                    let items = crate::menus::main_menu(fm);
                    crate::menus::open(fm, items, self.w - 10 - draw::MENU_W, draw::TOOL_H - 4, "≡");
                }
            }
            Act::SearchBtn | Act::FilterField => fm.focus = Focus::Filter,
            Act::FilterClear => {
                fm.filter_f.clear();
                fm.apply_filter();
            }
            Act::MItem(i) => fm.menu_pick(i, None),
            Act::MSub(j) => {
                if let Some(si) = fm.menu.as_ref().and_then(|m| m.sub.map(|s| s.0)) {
                    fm.menu_pick(si, Some(j));
                }
            }
            Act::MenuBg => fm.menu = None,
            Act::Dlg(k) => match k {
                "ok" => fm.dlg_ok(),
                "cancel" => fm.dlg_cancel(),
                "skip" => fm.conflict_answer(crate::ops::Resolve::Skip),
                "rename" => fm.conflict_answer(crate::ops::Resolve::Rename),
                "replace" => fm.conflict_answer(crate::ops::Resolve::Replace),
                "all" => {
                    if let Some((Dlg::Conflict { all, .. }, _)) = &mut fm.dlg {
                        *all = !*all;
                    }
                }
                "remember" => {
                    if let Some((Dlg::OpenWith { remember, .. }, _)) = &mut fm.dlg {
                        *remember = !*remember;
                    }
                }
                _ => {}
            },
            Act::DlgApp(n) => {
                if let Some((Dlg::OpenWith { sel, .. }, _)) = &mut fm.dlg {
                    *sel = n;
                }
                if double {
                    fm.dlg_ok();
                }
            }
            Act::DlgBit(b) => fm.chmod(b),
            Act::SBool(k) => {
                let c = &mut fm.cfg;
                match k {
                    "hidden" => c.hidden = !c.hidden,
                    "foldersFirst" => c.folders_first = !c.folders_first,
                    "thumbs" => c.thumbs = !c.thumbs,
                    "sidebar" => c.sidebar = !c.sidebar,
                    "info" => c.info = !c.info,
                    "singleClick" => c.single_click = !c.single_click,
                    "confirmTrash" => c.confirm_trash = !c.confirm_trash,
                    "split" => c.split = !c.split,
                    "desc" => c.desc = !c.desc,
                    "devices" => c.devices = !c.devices,
                    "network" => c.network = !c.network,
                    _ => {}
                }
                if matches!(k, "devices" | "network") {
                    fm.refresh_devices();
                }
                fm.refilter_all();
            }
            Act::SCycle(k) => {
                match k {
                    "view" => {
                        let m = if fm.mode() == crate::fm::Mode::Grid { crate::fm::Mode::List } else { crate::fm::Mode::Grid };
                        fm.run(Cmd::Mode(m));
                    }
                    "sort" => {
                        let next = match fm.cfg.sort.as_str() {
                            "name" => "size",
                            "size" => "time",
                            "time" => "type",
                            _ => "name",
                        };
                        fm.cfg.sort = next.into();
                        fm.refilter_all();
                    }
                    _ => {}
                }
            }
            Act::PickOk => fm.pick_accept(),
            Act::PickCancel => fm.pick_cancel(),
            Act::PickName => {
                if let Some(p) = &mut fm.pick {
                    p.name_focus = true;
                }
            }
            Act::PickFilter => {
                if let Some(p) = &fm.pick {
                    let items: Vec<crate::fm::MItem> = p.filters.iter().enumerate().map(|(i, f)| crate::fm::MItem::new(&f.0, "", "", Cmd::PickFilter(i)).check(i == p.filter)).collect();
                    crate::menus::open(fm, items, x as i32, y as i32 - 10, "");
                }
            }
            Act::JobCancel(id) => {
                if let Some(j) = fm.jobs.iter().find(|j| j.id == id) {
                    j.stop.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
            Act::Toast => fm.toast = None,
            Act::Drag => {
                if double {
                    // двойной щелчок по шапке: развернуть и обратно (раньше только разворачивал)
                    if self.maximized {
                        self.window.unset_maximized();
                    } else {
                        self.window.set_maximized();
                    }
                }
            }
            Act::Dim => {
                if matches!(fm.dlg, Some((Dlg::Settings | Dlg::Props { .. } | Dlg::Errors(_), _))) {
                    fm.dlg_cancel();
                }
            }
            Act::Block | Act::Side | Act::PathField | Act::DlgField | Act::RenameField | Act::DlgCopy(_) | Act::SZoom | Act::Bar(_) => {}
        }
    }

    /// что под точкой (x, y) годится целью для броска: папка-элемент, место, сама панель
    pub(crate) fn drop_target(&self, x: f64, y: f64) -> Option<(PathBuf, Option<(usize, Option<usize>)>)> {
        let z = self.zone_at(x, y)?;
        match z.act {
            Act::Item(p, i) => {
                let v = self.fm.pane(p)?;
                let e = v.item(i)?;
                if e.dir {
                    Some((e.path.clone(), Some((p, Some(i)))))
                } else if v.trash {
                    None
                } else {
                    Some((v.dir.clone(), Some((p, None))))
                }
            }
            Act::Bg(p) => {
                let v = self.fm.pane(p)?;
                if v.search.is_some() {
                    return None;
                }
                Some((if v.trash { crate::trash::home_trash().join("files") } else { v.dir.clone() }, Some((p, None))))
            }
            Act::Place(i) => Some((self.fm.side.get(i)?.path.clone(), Some((usize::MAX, None)))),
            Act::Crumb(path) => Some((path, None)),
            _ => None,
        }
    }
}

/// что мышь делает в поле ввода
pub(crate) enum FieldMouse {
    /// щелчок: курсор сюда; с Shift — выделение до сюда
    Press(bool),
    /// протяжка с зажатой кнопкой: выделение от места щелчка
    Drag,
    /// двойной щелчок: слово
    Double,
}

impl App {
    /// поле ввода этого действия: где начинается его текст и ширина для прокрутки — как его рисуют
    /// (draw.rs field_text, pane.rs rename_field, yami-px Ui::field в диалогах)
    fn field_geo(a: &Act, r: R) -> Option<(i32, i32)> {
        Some(match a {
            Act::PathField | Act::PickName | Act::DlgField | Act::DlgFocus(_) => (r.x + 10, r.w - 20),
            Act::FilterField => (r.x + 28, r.w - 54),
            Act::RenameField => (r.x + 6, r.w - 10),
            _ => return None,
        })
    }

    fn is_field(a: &Act) -> bool {
        Self::field_geo(a, R::new(0, 0, 0, 0)).is_some()
    }

    /// мышь в поле ввода (#2): курсор, выделение протяжкой и словом. true — под мышью было поле
    pub(crate) fn field_mouse(&mut self, a: &Act, x: f64, how: FieldMouse) -> bool {
        let Some(r) = self.zones.iter().rev().find(|z| &z.act == a).map(|z| z.r) else { return false };
        let Some((ix, w)) = Self::field_geo(a, r) else { return false };
        let fonts = &mut self.fonts;
        let Some(f) = self.fm.field_of(a) else { return false };
        let x0 = ix - f.shift(fonts, crate::font::PX, w);
        let ci = f.char_at(fonts, crate::font::PX, x0, x as i32);
        match how {
            FieldMouse::Press(shift) => f.place(ci, shift),
            FieldMouse::Drag => f.place(ci, true),
            FieldMouse::Double => f.select_word(ci),
        }
        self.dirty = true;
        true
    }
}
