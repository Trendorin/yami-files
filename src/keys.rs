// Клавиатура. Сочетания ловятся по букве включённой латинской раскладки (Ctrl+A на AZERTY — там,
// где на ней A), а в нелатинской — по первой латинской из списка, без неё — по месту клавиши на
// us: ctrl+c работает и в русской раскладке.

use crate::fm::{Cmd, Dlg, Fm, Focus, Fx, Mode};
use crate::ui::Field;
use smithay_client_toolkit::seat::keyboard::Keysym;
use std::path::PathBuf;
use std::time::Instant;
use xkbcommon::xkb;

pub struct Key {
    pub sym: Keysym,
    /// буква, цифра или знак клавиши для сочетаний (Layouts::chord)
    pub ch: Option<char>,
    pub utf8: Option<String>,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

/// знаки клавиш по evdev-кодам (буквы, цифры и знаки — все ниже 64), 0 — без знака
type Table = [u8; 64];

/// us по местам клавиш: когда латинской раскладки нет совсем
const US: Table = {
    let mut t = [0u8; 64];
    let rows: [(usize, &[u8]); 4] = [(2, b"1234567890-="), (16, b"qwertyuiop[]"), (30, b"asdfghjkl;'`"), (43, b"\\zxcvbnm,./")];
    let mut r = 0;
    while r < rows.len() {
        let (at, keys) = rows[r];
        let mut i = 0;
        while i < keys.len() {
            t[at + i] = keys[i];
            i += 1;
        }
        r += 1;
    }
    t
};

/// раскладки для сочетаний: знаки клавиш каждой (None — нелатинская) и включённая. Карту xkb не
/// держим: таблицы по 64 байта берутся из неё, когда композитор её присылает
#[derive(Default)]
pub struct Layouts {
    groups: Vec<Option<Table>>,
    pub active: usize,
}

impl Layouts {
    pub fn from_keymap(km: &xkb::Keymap) -> Self {
        Layouts { groups: (0..km.num_layouts()).map(|g| latin_table(km, g)).collect(), active: 0 }
    }

    /// карта текстом, как её присылает wl_keyboard; не разобралась — как на us
    pub fn from_string(s: String) -> Self {
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        xkb::Keymap::new_from_string(&ctx, s, xkb::KEYMAP_FORMAT_TEXT_V1, xkb::KEYMAP_COMPILE_NO_FLAGS).map(|km| Self::from_keymap(&km)).unwrap_or_default()
    }

    /// знак клавиши (evdev-код) для сочетания: из включённой раскладки, если она латинская (AZERTY,
    /// QWERTZ, Dvorak); в нелатинской — из первой латинской в списке, без неё — по месту на us
    pub fn chord(&self, raw: u32) -> Option<char> {
        let t = self.groups.get(self.active).copied().flatten().or_else(|| self.groups.iter().flatten().next().copied()).unwrap_or(US);
        t.get(raw as usize).filter(|&&b| b != 0).map(|&b| b as char)
    }
}

/// знаки клавиш одной раскладки без Shift; None — раскладка нелатинская (латиницей меньше половины
/// букв). В ряду цифр знак без Shift уступает цифре с Shift (AZERTY: & → 1), кроме - и =
fn latin_table(km: &xkb::Keymap, g: u32) -> Option<Table> {
    let sym = |raw: usize, level: u32| km.key_get_syms_by_level(xkb::Keycode::new(raw as u32 + 8), g, level).first().and_then(|s| s.key_char()).filter(|c| c.is_ascii_graphic()).map(|c| c.to_ascii_lowercase() as u8);
    let mut t = [0u8; 64];
    for (raw, b) in t.iter_mut().enumerate() {
        *b = sym(raw, 0).unwrap_or(0);
        if (2..=13).contains(&raw) && !b.is_ascii_alphanumeric() && *b != b'-' && *b != b'=' {
            if let Some(d) = sym(raw, 1).filter(|d| d.is_ascii_digit()) {
                *b = d;
            }
        }
    }
    (t.iter().filter(|b| b.is_ascii_lowercase()).count() >= 13).then_some(t)
}

impl Key {
    fn printable(&self) -> Option<&str> {
        match &self.utf8 {
            Some(s) if !s.is_empty() && !s.chars().any(|c| c.is_control()) && !self.ctrl && !self.alt => Some(s),
            _ => None,
        }
    }
}

/// Ctrl+C, Ctrl+X, Ctrl+V в поле — просьба к буферу обмена. У edit нет App: просьбу забирает App::key
/// сразу после клавиши (take_field_clip) и идёт с ней в свой data device
pub enum FieldClip {
    Copy(String),
    Paste,
}

thread_local! {
    static FIELD_CLIP: std::cell::RefCell<Option<FieldClip>> = const { std::cell::RefCell::new(None) };
}

pub fn take_field_clip() -> Option<FieldClip> {
    FIELD_CLIP.with(|c| c.borrow_mut().take())
}

fn ask_clip(c: FieldClip) {
    FIELD_CLIP.with(|x| *x.borrow_mut() = Some(c));
}

/// правка однострочного поля; true — клавиша поглощена. Shift со стрелками, Home и End выделяет,
/// Ctrl+A — всё, Ctrl+C/X/V — буфер обмена
pub fn edit(f: &mut Field, k: &Key) -> bool {
    edit_with(f, k, true)
}

/// поле пароля: выделять и вставлять можно, скопировать или вырезать из него — нет
pub fn edit_secret(f: &mut Field, k: &Key) -> bool {
    edit_with(f, k, false)
}

fn edit_with(f: &mut Field, k: &Key, copy: bool) -> bool {
    match k.sym {
        Keysym::BackSpace => f.backspace(k.ctrl),
        Keysym::Delete => f.delete(),
        Keysym::Left if k.shift => f.select_left(),
        Keysym::Right if k.shift => f.select_right(),
        Keysym::Home if k.shift => f.select_home(),
        Keysym::End if k.shift => f.select_end(),
        Keysym::Left => f.left(),
        Keysym::Right => f.right(),
        Keysym::Home => f.home(),
        Keysym::End => f.end(),
        _ => {
            if k.ctrl {
                match k.ch {
                    Some('u') => f.clear(),
                    Some('a') => f.select_all(),
                    Some('c' | 'x') if !copy => {}
                    Some('c') => {
                        if let Some(s) = f.selected() {
                            ask_clip(FieldClip::Copy(s.to_string()));
                        }
                    }
                    Some('x') => {
                        if let Some(s) = f.cut() {
                            ask_clip(FieldClip::Copy(s));
                        }
                    }
                    Some('v') => ask_clip(FieldClip::Paste),
                    _ => return false,
                }
                return true;
            }
            match k.printable() {
                Some(s) => f.insert(s),
                None => return false,
            }
        }
    }
    true
}

fn expand(s: &str) -> PathBuf {
    crate::icons::uri_path(s.trim()).unwrap_or_else(|| crate::paths::expand(s))
}

/// дополнение пути по Tab: общий префикс подходящих папок
fn complete(f: &mut Field) {
    let text = f.text.clone();
    let p = expand(&text);
    let (dir, part) = if text.ends_with('/') { (p.clone(), String::new()) } else { (p.parent().map(|d| d.to_path_buf()).unwrap_or_default(), p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()) };
    let Ok(rd) = std::fs::read_dir(&dir) else { return };
    let mut hits: Vec<String> = rd.flatten().filter(|e| e.path().is_dir()).map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.starts_with(&part) && (!n.starts_with('.') || part.starts_with('.'))).collect();
    hits.sort();
    if hits.is_empty() {
        return;
    }
    let mut common = hits[0].clone();
    for h in &hits[1..] {
        while !h.starts_with(&common) {
            common.pop();
        }
    }
    let full = dir.join(&common);
    let mut s = full.to_string_lossy().to_string();
    if hits.len() == 1 {
        s.push('/');
    }
    let home = crate::paths::home().to_string_lossy().to_string();
    if text.starts_with('~') {
        if let Some(r) = s.strip_prefix(&home) {
            s = format!("~{r}");
        }
    }
    f.set(&s);
}

impl Fm {
    pub fn key(&mut self, k: &Key) {
        if self.menu.is_some() {
            self.menu_key(k);
            return;
        }
        if self.dlg.is_some() {
            self.dlg_key(k);
            return;
        }
        if self.v().rename.is_some() {
            self.rename_key(k);
            return;
        }
        match self.focus {
            Focus::Path => {
                match k.sym {
                    Keysym::Escape => self.focus = Focus::Content,
                    Keysym::Return | Keysym::KP_Enter => {
                        let p = expand(&self.path_f.text);
                        self.focus = Focus::Content;
                        if p.is_file() {
                            if let Some(d) = p.parent() {
                                self.go(d.to_path_buf());
                                self.vm().pending_sel = vec![p];
                            }
                        } else {
                            self.go(p);
                        }
                    }
                    Keysym::Tab => complete(&mut self.path_f),
                    _ => {
                        edit(&mut self.path_f, k);
                    }
                }
                return;
            }
            Focus::Filter => {
                match k.sym {
                    Keysym::Escape => {
                        self.filter_f.clear();
                        self.apply_filter();
                        self.focus = Focus::Content;
                    }
                    Keysym::Return | Keysym::KP_Enter | Keysym::Down => {
                        self.focus = Focus::Content;
                        if !self.v().items.is_empty() {
                            self.select_only(0);
                            if k.sym != Keysym::Down && self.v().items.len() == 1 {
                                self.activate(0);
                            }
                        }
                    }
                    _ => {
                        if edit(&mut self.filter_f, k) {
                            self.apply_filter();
                        }
                    }
                }
                return;
            }
            Focus::Content => {}
        }
        if let Some(p) = &mut self.pick {
            if p.name_focus {
                match k.sym {
                    Keysym::Return | Keysym::KP_Enter => self.pick_accept(),
                    Keysym::Escape => self.pick_cancel(),
                    Keysym::Tab | Keysym::Down => p.name_focus = false,
                    _ => {
                        edit(&mut p.name, k);
                        p.overwrite = None;
                    }
                }
                return;
            }
        }
        self.content_key(k);
    }

    pub fn pick_cancel(&mut self) {
        if let Some(p) = &mut self.pick {
            p.done = None;
        }
        self.fx.push(Fx::Close);
    }

    pub fn apply_filter(&mut self) {
        let q = self.filter_f.text.clone();
        let cfg = self.cfg.clone();
        let pf = self.pick_filter();
        let v = self.vm();
        v.filter = q;
        crate::fm::refilter(v, &cfg, pf.as_ref());
        v.cur = if v.items.is_empty() { None } else { Some(0) };
        v.target = 0.0;
    }

    fn content_key(&mut self, k: &Key) {
        let mode = self.mode();
        let cols = self.v().geo.get().cols.max(1);
        let page = {
            let g = self.v().geo.get();
            ((g.area.h - g.top) / g.ch.max(1)).max(1) * if mode == Mode::Grid { cols } else { 1 }
        };
        let (c, s, a) = (k.ctrl, k.shift, k.alt);
        match k.sym {
            Keysym::Up if a => self.up(),
            Keysym::Left if a => self.back(),
            Keysym::Right if a => self.forward(),
            Keysym::Return | Keysym::KP_Enter if a => self.run(Cmd::Props),
            Keysym::Up => self.move_cursor(if mode == Mode::Grid { -cols } else { -1 }, s, c),
            Keysym::Down => self.move_cursor(if mode == Mode::Grid { cols } else { 1 }, s, c),
            Keysym::Left if mode == Mode::Grid => self.move_cursor(-1, s, c),
            Keysym::Right if mode == Mode::Grid => self.move_cursor(1, s, c),
            Keysym::Page_Up if c => self.tab = (self.tab + self.tabs.len() - 1) % self.tabs.len(),
            Keysym::Page_Down if c => self.tab = (self.tab + 1) % self.tabs.len(),
            Keysym::Page_Up => self.move_cursor(-page, s, false),
            Keysym::Page_Down => self.move_cursor(page, s, false),
            Keysym::Home => self.move_cursor(-100000, s, false),
            Keysym::End => self.move_cursor(100000, s, false),
            Keysym::Return | Keysym::KP_Enter => {
                if self.pick.is_some() && self.v().cur_entry().map(|e| !e.dir).unwrap_or(true) {
                    self.pick_accept();
                } else if self.v().sel.len() > 1 {
                    self.run(Cmd::Open);
                } else if let Some(i) = self.v().cur {
                    self.activate(i);
                }
            }
            Keysym::BackSpace => self.up(),
            Keysym::Escape => {
                if self.pick.is_some() {
                    self.pick_cancel();
                } else if !self.filter_f.text.is_empty() {
                    self.filter_f.clear();
                    self.apply_filter();
                } else {
                    self.vm().sel.clear();
                }
            }
            Keysym::Tab if self.tabv().panes.len() > 1 && !c => {
                let o = 1 - self.tabv().active;
                self.set_active(o);
            }
            Keysym::Tab if c => {
                let n = self.tabs.len();
                self.tab = if s { (self.tab + n - 1) % n } else { (self.tab + 1) % n };
                self.fx.push(Fx::Title(self.title()));
            }
            Keysym::ISO_Left_Tab if c => {
                let n = self.tabs.len();
                self.tab = (self.tab + n - 1) % n;
                self.fx.push(Fx::Title(self.title()));
            }
            Keysym::Tab if self.pick.as_ref().map(|p| p.save).unwrap_or(false) => {
                if let Some(p) = &mut self.pick {
                    p.name_focus = true;
                }
            }
            Keysym::F2 => self.run(Cmd::Rename),
            Keysym::F3 => self.run(Cmd::Split),
            Keysym::F4 => self.run(Cmd::Terminal),
            Keysym::F5 => self.run(Cmd::Reload),
            Keysym::F9 => self.cfg.sidebar = !self.cfg.sidebar,
            Keysym::F11 => self.run(Cmd::Info),
            Keysym::Delete if s => self.run(Cmd::Delete),
            Keysym::Delete => self.run(Cmd::Trash),
            Keysym::Menu => self.fx.push(Fx::Title(String::new())),
            _ if c => match k.ch {
                Some('c') if a => self.run(Cmd::CopyPath),
                Some('c') => self.run(Cmd::Copy),
                Some('x') => self.run(Cmd::Cut),
                Some('v') => self.run(Cmd::Paste),
                Some('a') => self.run(Cmd::SelectAll),
                Some('i') => self.run(Cmd::Invert),
                Some('z') => self.run(Cmd::Undo),
                Some('h') => self.run(Cmd::Hidden),
                Some('l') => self.edit_path(),
                Some('f') => self.focus = Focus::Filter,
                Some('t') => self.run(Cmd::NewTab),
                Some('w') => self.run(Cmd::CloseTab),
                Some('n') if s => self.run(Cmd::NewFolder),
                Some('n') => self.run(Cmd::NewWindow),
                Some('q') => self.fx.push(Fx::Close),
                Some('1') => self.run(Cmd::Mode(Mode::Grid)),
                Some('2') => self.run(Cmd::Mode(Mode::List)),
                Some('=') => self.run(Cmd::Zoom(1)),
                Some('-') => self.run(Cmd::Zoom(-1)),
                Some(',') => self.run(Cmd::Settings),
                _ => {}
            },
            _ => {
                // набор с клавиатуры: прыжок к имени, которое так начинается
                if let Some(ch) = k.printable() {
                    let ch = ch.to_string();
                    if self.typeahead.1.elapsed().as_millis() > 900 {
                        self.typeahead.0.clear();
                    }
                    self.typeahead.0.push_str(&ch.to_lowercase());
                    self.typeahead.1 = Instant::now();
                    let q = self.typeahead.0.clone();
                    let v = self.v();
                    let start = v.cur.map(|c| if q.chars().count() == 1 { c + 1 } else { c }).unwrap_or(0);
                    let n = v.items.len();
                    let hit = (0..n).map(|i| (start + i) % n.max(1)).find(|&i| v.item(i).map(|e| e.name.to_lowercase().starts_with(&q)).unwrap_or(false));
                    if let Some(i) = hit {
                        self.select_only(i);
                        self.reveal_cursor();
                    }
                }
            }
        }
    }

    pub fn edit_path(&mut self) {
        let d = self.v().dir.clone();
        let s = crate::fsx::pretty(&d);
        self.path_f.set(&if s.ends_with('/') { s } else { s + "/" });
        self.focus = Focus::Path;
    }

    fn rename_key(&mut self, k: &Key) {
        let v = self.vm();
        let Some(r) = v.rename.as_mut() else { return };
        // имя без расширения выделено с самого начала: набор и стирание заменяют его, как в любом поле
        match k.sym {
            Keysym::Escape => v.rename = None,
            Keysym::Return | Keysym::KP_Enter => self.finish_rename(),
            _ => {
                edit(&mut r.f, k);
            }
        }
    }

    fn menu_key(&mut self, k: &Key) {
        let Some(m) = self.menu.as_mut() else { return };
        let in_sub = m.sub.is_some() && m.sub_hover.is_some();
        let items: Vec<bool> = if in_sub { m.items[m.sub.unwrap().0].sub.iter().map(|i| i.on && !i.is_sep()).collect() } else { m.items.iter().map(|i| i.on && !i.is_sep()).collect() };
        let step = |cur: Option<usize>, d: i32| -> Option<usize> {
            let n = items.len() as i32;
            let mut i = cur.map(|c| c as i32).unwrap_or(if d > 0 { -1 } else { n });
            for _ in 0..n {
                i = (i + d).rem_euclid(n.max(1));
                if items[i as usize] {
                    return Some(i as usize);
                }
            }
            cur
        };
        match k.sym {
            Keysym::Escape => {
                if in_sub {
                    m.sub_hover = None;
                    m.sub = None;
                } else {
                    self.menu = None;
                }
            }
            Keysym::Down | Keysym::Up => {
                let d = if k.sym == Keysym::Down { 1 } else { -1 };
                if in_sub {
                    m.sub_hover = step(m.sub_hover, d);
                } else {
                    m.hover = step(m.hover, d);
                    m.sub = None;
                }
            }
            Keysym::Right => {
                if let Some(h) = m.hover {
                    if !m.items[h].sub.is_empty() {
                        m.sub = Some((h, Instant::now()));
                        m.sub_hover = Some(0);
                    }
                }
            }
            Keysym::Left => {
                m.sub = None;
                m.sub_hover = None;
            }
            Keysym::Return | Keysym::KP_Enter | Keysym::space => {
                if in_sub {
                    let (si, _) = m.sub.unwrap();
                    let j = m.sub_hover.unwrap();
                    self.menu_pick(si, Some(j));
                } else if let Some(h) = m.hover {
                    self.menu_pick(h, None);
                }
            }
            _ => {}
        }
    }

    /// выбран пункт меню (j — пункт подменю)
    pub fn menu_pick(&mut self, i: usize, j: Option<usize>) {
        let Some(m) = self.menu.as_mut() else { return };
        let Some(it) = m.items.get(i).cloned() else { return };
        let it = match j {
            Some(j) => match it.sub.get(j) {
                Some(s) => s.clone(),
                None => return,
            },
            None => it,
        };
        if !it.sub.is_empty() {
            m.sub = Some((i, Instant::now()));
            m.sub_hover = None;
            return;
        }
        if !it.on {
            return;
        }
        self.menu = None;
        self.run(it.cmd);
    }

    fn dlg_key(&mut self, k: &Key) {
        let Some((d, _)) = self.dlg.as_mut() else { return };
        match k.sym {
            Keysym::Escape => {
                self.dlg_cancel();
                return;
            }
            Keysym::Return | Keysym::KP_Enter => {
                self.dlg_ok();
                return;
            }
            _ => {}
        }
        match d {
            Dlg::Name { f, err, .. } => {
                if edit(f, k) {
                    err.clear();
                }
            }
            Dlg::Server { addr, user, pass, field, err, busy, .. } => {
                if *busy {
                    return;
                }
                match k.sym {
                    Keysym::Tab | Keysym::Down => *field = (*field + 1) % 3,
                    Keysym::ISO_Left_Tab | Keysym::Up => *field = (*field + 2) % 3,
                    _ => {
                        let ok = match field {
                            0 => edit(addr, k),
                            1 => edit(user, k),
                            _ => edit_secret(pass, k),
                        };
                        if ok {
                            err.clear();
                        }
                    }
                }
            }
            Dlg::Unlock { pass, err, busy, .. } => {
                if !*busy && edit_secret(pass, k) {
                    err.clear();
                }
            }
            Dlg::OpenWith { f, sel, scroll, .. } => match k.sym {
                Keysym::Down => *sel += 1,
                Keysym::Up => *sel = sel.saturating_sub(1),
                _ => {
                    if edit(f, k) {
                        *sel = 0;
                        *scroll = 0;
                    }
                }
            },
            _ => {}
        }
        if let Some((Dlg::OpenWith { .. }, _)) = &self.dlg {
            self.refresh_open_list();
        }
    }
}

#[cfg(test)]
mod t {
    use super::*;

    /// раскладки по именам xkb, как их собирает композитор; `active` — включённая
    fn kb(layout: &str, active: usize) -> Layouts {
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let km = xkb::Keymap::new_from_names(&ctx, "evdev", "pc105", layout, "", None, xkb::KEYMAP_COMPILE_NO_FLAGS).expect(layout);
        Layouts { active, ..Layouts::from_keymap(&km) }
    }

    // evdev-коды мест клавиш на us
    const Q: u32 = 16;
    const W: u32 = 17;
    const A: u32 = 30;
    const Z: u32 = 44;
    const C: u32 = 46;
    const M: u32 = 50;
    const COMMA: u32 = 51;
    const ONE: u32 = 2;
    const SIX: u32 = 7;
    const MINUS: u32 = 12;
    const EQ: u32 = 13;

    #[test]
    fn qwerty() {
        let k = kb("us", 0);
        assert_eq!([Q, W, A, Z, C, COMMA, ONE, MINUS, EQ].map(|r| k.chord(r)), [Some('q'), Some('w'), Some('a'), Some('z'), Some('c'), Some(','), Some('1'), Some('-'), Some('=')]);
    }

    #[test]
    fn azerty() {
        // буквы — где они на AZERTY; цифры — ряд &é"…, минус — на месте 6, запятая — на месте M
        let k = kb("fr", 0);
        assert_eq!([Q, W, A, Z, C, M, COMMA].map(|r| k.chord(r)), [Some('a'), Some('z'), Some('q'), Some('w'), Some('c'), Some(','), Some(';')]);
        assert_eq!([ONE, ONE + 1, SIX, MINUS, EQ].map(|r| k.chord(r)), [Some('1'), Some('2'), Some('-'), Some(')'), Some('=')]);
    }

    #[test]
    fn qwertz_dvorak() {
        assert_eq!(kb("de", 0).chord(21), Some('z'));
        assert_eq!(kb("de", 0).chord(Z), Some('y'));
        // Dvorak: на месте C — j, на месте L — n
        let k = kb("us(dvorak)", 0);
        assert_eq!([C, 38, A].map(|r| k.chord(r)), [Some('j'), Some('n'), Some('a')]);
    }

    #[test]
    fn russian() {
        // в русской — по первой латинской: ru,us и us,ru дают одно, fr,ru — места AZERTY
        for (layout, ru) in [("ru,us", 0), ("us,ru", 1)] {
            let k = kb(layout, ru);
            assert_eq!([C, Z, COMMA, ONE].map(|r| k.chord(r)), [Some('c'), Some('z'), Some(','), Some('1')], "{layout}");
        }
        let k = kb("fr,ru", 1);
        assert_eq!([Q, C, ONE].map(|r| k.chord(r)), [Some('a'), Some('c'), Some('1')]);
        assert_eq!(kb("fr,ru", 0).chord(Q), Some('a'));
        // ни одной латинской — места клавиш на us, как было
        let k = kb("ru", 0);
        assert_eq!([Q, C, COMMA].map(|r| k.chord(r)), [Some('q'), Some('c'), Some(',')]);
        assert_eq!(kb("gr", 0).chord(A), Some('a'));
    }

    #[test]
    fn from_text() {
        // карта текстом, как от композитора: та же, что из имён
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let km = xkb::Keymap::new_from_names(&ctx, "evdev", "pc105", "fr,ru", "", None, xkb::KEYMAP_COMPILE_NO_FLAGS).unwrap();
        let k = Layouts { active: 1, ..Layouts::from_string(km.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)) };
        assert_eq!([Q, C].map(|r| k.chord(r)), [Some('a'), Some('c')]);
        assert_eq!(Layouts::from_string("nonsense".into()).chord(Q), Some('q'));
    }

    #[test]
    fn no_keymap() {
        let k = Layouts::default();
        assert_eq!([Q, A, 43, 53, 1, 63].map(|r| k.chord(r)), [Some('q'), Some('a'), Some('\\'), Some('/'), None, None]);
        assert_eq!(k.chord(1000), None);
    }
}
