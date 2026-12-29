//! Ядро: выбранное окно, снимки, перевод координат снимка в экранные, ввод мыши и клавиатуры
//! с проверками безопасности перед каждым действием.

use crate::config::Config;
use crate::killswitch::{self, Stop};
use crate::{keys, platform, policy};
use base64::Engine;
use enigo::{Axis, Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};
use image::{imageops::FilterType, DynamicImage, ImageFormat, RgbaImage};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use xcap::Window;

pub enum Out {
    Text(String),
    Image { png_b64: String, note: String },
}
pub type R = Result<Out, String>;

#[derive(Clone)]
pub struct Target {
    pub id: u32,
    pub pid: u32,
    pub app: String,
    pub title: String,
}

#[derive(Clone, Copy, PartialEq)]
struct Geo {
    x: i32,
    y: i32,
    w: u32,
    h: u32,
}

impl Geo {
    fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w as i32 && y < self.y + self.h as i32
    }
}

struct Shot {
    geo: Geo,
    sent_w: u32,
    sent_h: u32,
}

pub struct Pilot {
    cfg: Config,
    stop: Arc<Stop>,
    enigo: Option<Enigo>,
    target: Option<Target>,
    shot: Option<Shot>,
    /// Левая кнопка нажата нами (left_mouse_down) и ещё не отпущена.
    left_down: bool,
}

/// Процесс завершается или окно освобождено — кнопка не должна остаться нажатой.
impl Drop for Pilot {
    fn drop(&mut self) {
        self.release_button();
    }
}

fn es<T: std::fmt::Display>(x: T) -> String {
    x.to_string()
}
fn ie<T: std::fmt::Debug>(x: T) -> String {
    format!("ошибка ввода: {x:?}")
}

fn geo(w: &Window) -> Result<Geo, String> {
    Ok(Geo {
        x: w.x().map_err(es)?,
        y: w.y().map_err(es)?,
        w: w.width().map_err(es)?,
        h: w.height().map_err(es)?,
    })
}

/// Диагностика: распознать текст окна и проверить запретные фразы (только для отладки,
/// печатает распознанный текст — запускать на тестовых окнах).
pub fn ocr_window(id: u32, cfg: &Config) -> Result<String, String> {
    let w = find(id)?;
    let img = w.capture_image().map_err(|e| format!("не удалось снять окно: {e}"))?;
    let t0 = std::time::Instant::now();
    let text = crate::ocr::recognize(&img)?;
    let ms = t0.elapsed().as_millis();
    let hit = crate::ocr::find_protected(&text, &cfg.blocked_targets);
    Ok(format!(
        "окно {}x{}, распознавание {ms} мс, символов {}\n--- текст ---\n{text}\n--- нормализовано ---\n{}\n--- список запретов {:?} ---\nсовпадение: {:?}",
        img.width(), img.height(), text.chars().count(), crate::ocr::normalize(&text), cfg.blocked_targets, hit
    ))
}

/// Имя приложения для людей: если ОС отдаёт полный путь к exe — только имя файла без расширения.
pub fn app_name(w: &Window) -> String {
    let raw = w.app_name().unwrap_or_default();
    if raw.contains('\\') || raw.contains('/') {
        let file = raw.rsplit(['\\', '/']).next().unwrap_or(&raw);
        return file.strip_suffix(".exe").or_else(|| file.strip_suffix(".EXE")).unwrap_or(file).to_string();
    }
    raw
}

fn find(id: u32) -> Result<Window, String> {
    Window::all()
        .map_err(|e| format!("не удалось получить список окон: {e}"))?
        .into_iter()
        .find(|w| w.id().ok() == Some(id))
        .ok_or_else(|| format!("окно {id} не найдено (закрыто?)"))
}

/// Размер снимка, который отдаём модели: длинная сторона и число пикселей в пределах настроек.
pub fn fit(w: u32, h: u32, long_edge: u32, max_px: u32) -> (u32, u32) {
    let (wf, hf) = (w.max(1) as f64, h.max(1) as f64);
    let s = 1f64
        .min(long_edge as f64 / wf.max(hf))
        .min((max_px as f64 / (wf * hf)).sqrt());
    (((wf * s).round() as u32).max(1), ((hf * s).round() as u32).max(1))
}

fn png(img: RgbaImage) -> Result<Vec<u8>, String> {
    let mut buf = std::io::Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(img)
        .write_to(&mut buf, ImageFormat::Png)
        .map_err(|e| format!("PNG: {e}"))?;
    Ok(buf.into_inner())
}

pub fn windows_json(cfg: &Config) -> Result<Value, String> {
    let mut out = vec![];
    for w in Window::all().map_err(es)? {
        if w.is_minimized().unwrap_or(false) {
            continue;
        }
        let (Ok(id), Ok(g)) = (w.id(), geo(&w)) else { continue };
        if g.w < 40 || g.h < 40 {
            continue;
        }
        let title = w.title().unwrap_or_default();
        let app = app_name(&w);
        if title.trim().is_empty() && app.trim().is_empty() {
            continue;
        }
        let allowed = policy::window_allowed(cfg, &app, &title);
        out.push(json!({
            "window_id": id, "app": app, "title": title, "pid": w.pid().unwrap_or(0),
            "x": g.x, "y": g.y, "width": g.w, "height": g.h,
            "focused": w.is_focused().unwrap_or(false),
            "allowed": allowed.is_ok(),
        }));
    }
    Ok(Value::Array(out))
}

/// Список запретов есть, а прочитать текст окна нельзя: где запретная цель — неизвестно, поэтому отказ.
fn blocklist_blind(e: &str) -> Result<(), String> {
    crate::journal::write("blocklist_unavailable", None, json!({}), Err(e));
    Err(format!(
        "Не выполнено: у пользователя есть список запретов, а проверить текст в окне не удалось ({e}). \
         Клик и Enter отклоняются, чтобы не задеть запретную цель. Попросите человека выполнить это действие самому."
    ))
}

/// Под точкой должно быть именно выбранное окно: другое окно того же приложения — тоже помеха.
#[cfg(any(target_os = "macos", test))]
fn cover_verdict(target: u32, under: Option<u32>) -> Result<(), String> {
    match under {
        Some(id) if id == target => Ok(()),
        Some(_) => Err("точку перекрывает другое окно — выведите выбранное окно наверх и сделайте новый screenshot".into()),
        None => Err("не удалось определить, какое окно находится в этой точке, — действие отклонено".into()),
    }
}

impl Pilot {
    pub fn new(cfg: Config, stop: Arc<Stop>) -> Self {
        Pilot { cfg, stop, enigo: None, target: None, shot: None, left_down: false }
    }

    fn release_button(&mut self) {
        if std::mem::take(&mut self.left_down) {
            if let Some(en) = self.enigo.as_mut() {
                let _ = en.button(Button::Left, Direction::Release);
            }
        }
    }

    pub fn log_typed_text(&self) -> bool {
        self.cfg.log_typed_text
    }

    pub fn log(&self, action: &str, args: Value, res: &R) {
        let window = self.target.as_ref().map(|t| json!({"id": t.id, "app": t.app, "title": t.title}));
        let outcome = match res {
            Ok(Out::Text(t)) => Ok(if t.len() > 200 { "ok" } else { t.as_str() }),
            Ok(Out::Image { note, .. }) => Ok(note.as_str()),
            Err(m) => Err(m.as_str()),
        };
        crate::journal::write(action, window, args, outcome);
    }

    // ---------- выбор окна ----------

    pub fn list_windows(&self) -> R {
        #[cfg(target_os = "macos")]
        crate::mac::ensure_screen()?;
        let v = windows_json(&self.cfg)?;
        Ok(Out::Text(serde_json::to_string_pretty(&v).map_err(es)?))
    }

    pub fn select_window(&mut self, id: u32) -> R {
        #[cfg(target_os = "macos")]
        crate::mac::ensure_screen()?;
        let w = find(id)?;
        let app = app_name(&w);
        let title = w.title().unwrap_or_default();
        let pid = w.pid().map_err(es)?;
        policy::window_allowed(&self.cfg, &app, &title)?;
        let trusted = self.cfg.trusted_apps.iter().any(|a| a.eq_ignore_ascii_case(&app));
        // После стопа — только новое «Да» человека, даже для доверенного приложения.
        if !trusted || self.stop.stopped() {
            let allowed = platform::confirm(
                "WorkDesk AI Pilot — разрешить ИИ управлять окном?",
                &format!(
                    "ИИ-агент просит управлять окном:\n\n{app} — «{title}»\n\n\
                     Он будет видеть только это окно и нажимать в нём мышью и клавиатурой.\n\
                     Пароли, коды и платёжные данные он вводить не будет.\n\n\
                     Остановить в любой момент: {} или увести мышь в левый верхний угол экрана.\n\n\
                     Разрешить?",
                    killswitch::KEYS
                ),
            );
            if !allowed {
                self.target = None;
                self.shot = None;
                return Err("пользователь не разрешил управлять этим окном".into());
            }
        }
        self.release_button();
        self.stop.reset();
        self.target = Some(Target { id, pid, app: app.clone(), title: title.clone() });
        self.shot = None;
        // Разрешение на ввод спрашиваем только теперь, когда человек согласился отдать окно.
        #[cfg(target_os = "macos")]
        if !crate::mac::request_accessibility() {
            return Ok(Out::Text(format!("Окно выбрано: {app} — «{title}». {}", crate::mac::NEED_ACCESS)));
        }
        Ok(Out::Text(format!("Окно выбрано: {app} — «{title}». Дальше: screenshot.")))
    }

    pub fn release(&mut self) -> R {
        self.release_button();
        self.target = None;
        self.shot = None;
        Ok(Out::Text("Окно освобождено, управление завершено.".into()))
    }

    pub fn status(&self) -> R {
        Ok(Out::Text(
            json!({
                "window": self.target.as_ref().map(|t| json!({"id": t.id, "app": t.app, "title": t.title})),
                "stopped": self.stop.stopped(),
                "stop_working": self.stop.alive(),
                "last_screenshot": self.shot.as_ref().map(|s| json!([s.sent_w, s.sent_h])),
                "config": crate::config::app_dir().join("config.json"),
                "journal": crate::config::log_dir(),
                "stop_hotkey": format!("{} или мышь в левый верхний угол", killswitch::KEYS),
            })
            .to_string(),
        ))
    }

    /// Проверки перед каждым действием: стоп, окно на месте, тот же процесс, не запрещено.
    fn live(&mut self) -> Result<Window, String> {
        if let Err(e) = self.stop.check_start() {
            self.release_button();
            if self.stop.stopped() {
                self.target = None;
                self.shot = None;
            }
            return Err(e);
        }
        let t = self
            .target
            .clone()
            .ok_or("окно не выбрано: вызовите list_windows, затем select_window")?;
        let w = match find(t.id) {
            Ok(w) => w,
            Err(e) => {
                self.target = None;
                return Err(e);
            }
        };
        if w.pid().unwrap_or(0) != t.pid {
            self.target = None;
            return Err("под этим id теперь окно другого процесса — выберите окно заново".into());
        }
        let title = w.title().unwrap_or_default();
        policy::window_allowed(&self.cfg, &t.app, &title)?;
        if let Some(tt) = self.target.as_mut() {
            tt.title = title;
        }
        Ok(w)
    }

    /// Список запретов пользователя. Видеть цель на экране можно. Клик по строке с ней или по
    /// кнопке запуска («1С:Предприятие», «Войти», «ОК»…), пока она видна, — только с одобрения
    /// пользователя в системном диалоге.
    fn guard_click(&mut self, w: &Window, _sx: i32, sy: i32) -> Result<(), String> {
        if self.cfg.blocked_targets.is_empty() {
            return Ok(());
        }
        let g = geo(w)?;
        let img = w.capture_image().map_err(|e| format!("не удалось снять окно: {e}"))?;
        let lines = match crate::ocr::recognize_lines(&img) {
            Ok(l) => l,
            Err(e) => return blocklist_blind(&e),
        };
        let all = lines.iter().map(|l| l.0.as_str()).collect::<Vec<_>>().join("\n");
        let Some(blocked) = crate::ocr::find_protected(&all, &self.cfg.blocked_targets).map(String::from) else {
            return Ok(());
        };
        let iy = (sy - g.y) as f32 * img.height() as f32 / g.h.max(1) as f32;
        let row = lines
            .iter()
            .filter(|(_, r)| iy >= r.1 - 6.0 && iy <= r.1 + r.3 + 6.0)
            .map(|l| l.0.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let on_row = crate::ocr::find_protected(&row, &self.cfg.blocked_targets).is_some();
        if !(on_row || crate::ocr::is_launch_control(&row)) {
            return Ok(());
        }
        let what: String = row.chars().take(60).collect();
        self.ask_override(&blocked, &format!("нажать «{what}»"))
    }

    /// Enter может открыть выделенную запрещённую цель: если она видна — спросить пользователя.
    fn guard_enter(&mut self, w: &Window) -> Result<(), String> {
        if self.cfg.blocked_targets.is_empty() {
            return Ok(());
        }
        let img = w.capture_image().map_err(|e| format!("не удалось снять окно: {e}"))?;
        let lines = match crate::ocr::recognize_lines(&img) {
            Ok(l) => l,
            Err(e) => return blocklist_blind(&e),
        };
        let all = lines.iter().map(|l| l.0.as_str()).collect::<Vec<_>>().join("\n");
        match crate::ocr::find_protected(&all, &self.cfg.blocked_targets).map(String::from) {
            Some(blocked) => self.ask_override(&blocked, "нажать Enter"),
            None => Ok(()),
        }
    }

    fn ask_override(&mut self, blocked: &str, what: &str) -> Result<(), String> {
        let ok = platform::confirm(
            "WorkDesk AI Pilot — цель из вашего списка запретов",
            &format!(
                "ИИ хочет {what}.\n\nВ окне видна «{blocked}» — она в вашем списке запретов: \
                 без вашего одобрения ИИ в неё не заходит и ничего в ней не делает.\n\n\
                 Разрешить это одно действие?"
            ),
        );
        let window = self.target.as_ref().map(|t| json!({"id": t.id, "app": t.app}));
        crate::journal::write(
            "blocklist_check",
            window,
            json!({"target": blocked, "action": what}),
            if ok { Ok("разрешено пользователем") } else { Err("отклонено") },
        );
        if ok {
            Ok(())
        } else {
            Err(format!(
                "Не выполнено: «{blocked}» в списке запретов пользователя, и он не разрешил это действие. \
                 Не открывайте эту цель и ничего в ней не делайте; если она нужна — спросите пользователя."
            ))
        }
    }

    fn tid(&self) -> u32 {
        self.target.as_ref().map(|t| t.id).unwrap_or(0)
    }

    fn enigo(&mut self) -> Result<&mut Enigo, String> {
        if self.enigo.is_none() {
            // Системный запрос разрешения показывает select_window, не библиотека ввода.
            let en = Enigo::new(&Settings { open_prompt_to_get_permissions: false, ..Settings::default() })
                .map_err(|e| format!("нет доступа к вводу (macOS: «Универсальный доступ»): {e:?}"))?;
            self.enigo = Some(en);
        }
        Ok(self.enigo.as_mut().expect("enigo"))
    }

    // ---------- снимки ----------

    pub fn screenshot(&mut self) -> R {
        let w = self.live()?;
        if w.is_minimized().unwrap_or(false) {
            platform::bring_to_front(self.tid());
            std::thread::sleep(Duration::from_millis(300));
        }
        let g = geo(&w)?;
        let img = w.capture_image().map_err(|e| format!("не удалось снять окно: {e}"))?;
        let (sw, sh) = fit(img.width(), img.height(), self.cfg.max_long_edge, self.cfg.max_pixels);
        let small = if (sw, sh) == (img.width(), img.height()) {
            img
        } else {
            image::imageops::resize(&img, sw, sh, FilterType::Triangle)
        };
        let data = png(small)?;
        if self.cfg.save_screenshots {
            crate::journal::save_png(&data);
        }
        self.shot = Some(Shot { geo: g, sent_w: sw, sent_h: sh });
        let title = self.target.as_ref().map(|t| t.title.clone()).unwrap_or_default();
        Ok(Out::Image {
            png_b64: base64::engine::general_purpose::STANDARD.encode(&data),
            note: format!("Снимок {sw}x{sh} окна «{title}». Координаты действий — в пикселях этого снимка."),
        })
    }

    pub fn zoom(&mut self, r: [f64; 4]) -> R {
        let w = self.live()?;
        let (sent_w, sent_h) = match &self.shot {
            Some(s) => (s.sent_w as f64, s.sent_h as f64),
            None => return Err("сначала сделайте screenshot".into()),
        };
        let img = w.capture_image().map_err(|e| format!("не удалось снять окно: {e}"))?;
        let (fx, fy) = (img.width() as f64 / sent_w, img.height() as f64 / sent_h);
        let x0 = (r[0].min(r[2]).max(0.0) * fx) as u32;
        let y0 = (r[1].min(r[3]).max(0.0) * fy) as u32;
        let x1 = ((r[0].max(r[2]) * fx) as u32).min(img.width());
        let y1 = ((r[1].max(r[3]) * fy) as u32).min(img.height());
        if x1 <= x0 + 1 || y1 <= y0 + 1 {
            return Err("пустая или неверная область zoom".into());
        }
        let crop = image::imageops::crop_imm(&img, x0, y0, x1 - x0, y1 - y0).to_image();
        let (zw, zh) = fit(crop.width(), crop.height(), self.cfg.max_long_edge, self.cfg.max_pixels);
        let crop = if (zw, zh) == (crop.width(), crop.height()) {
            crop
        } else {
            image::imageops::resize(&crop, zw, zh, FilterType::Triangle)
        };
        let data = png(crop)?;
        Ok(Out::Image {
            png_b64: base64::engine::general_purpose::STANDARD.encode(&data),
            note: format!(
                "Увеличенный фрагмент [{}, {}, {}, {}]. Координаты для кликов — по-прежнему по полному снимку.",
                r[0], r[1], r[2], r[3]
            ),
        })
    }

    // ---------- координаты ----------

    fn to_screen(&mut self, w: &Window, x: f64, y: f64) -> Result<(i32, i32), String> {
        let s = self.shot.as_ref().ok_or("сначала сделайте screenshot")?;
        let g = geo(w)?;
        if g.w != s.geo.w || g.h != s.geo.h {
            return Err("размер окна изменился — сделайте новый screenshot".into());
        }
        if x < 0.0 || y < 0.0 || x >= s.sent_w as f64 || y >= s.sent_h as f64 {
            return Err(format!("точка ({x}, {y}) вне снимка {}x{}", s.sent_w, s.sent_h));
        }
        let sx = g.x + (x * g.w as f64 / s.sent_w as f64).round() as i32;
        let sy = g.y + (y * g.h as f64 / s.sent_h as f64).round() as i32;
        if sx.abs() <= killswitch::CORNER + 1 && sy.abs() <= killswitch::CORNER + 1 {
            return Err("точка совпадает с углом-стопом экрана".into());
        }
        self.not_covered(w, sx, sy)?;
        Ok((sx, sy))
    }

    #[cfg(windows)]
    fn not_covered(&self, _w: &Window, sx: i32, sy: i32) -> Result<(), String> {
        let pid = self.target.as_ref().map(|t| t.pid).unwrap_or(0);
        match platform::point_owner_pid(sx, sy) {
            Some(p) if p != pid => Err(format!(
                "в этой точке другое окно (процесс {p}) — ИИ нажимает только в выбранном окне. \
                 Выведите окно наверх (focus_window) и сделайте новый screenshot."
            )),
            _ => Ok(()),
        }
    }

    #[cfg(target_os = "macos")]
    fn not_covered(&self, _w: &Window, sx: i32, sy: i32) -> Result<(), String> {
        cover_verdict(self.tid(), crate::mac::window_at(sx, sy))
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    fn not_covered(&self, w: &Window, sx: i32, sy: i32) -> Result<(), String> {
        let Some(t) = self.target.as_ref() else { return Ok(()) };
        let my_z = w.z().unwrap_or(i32::MIN);
        for o in Window::all().map_err(es)? {
            if o.id().ok() == Some(t.id) || o.pid().unwrap_or(0) == t.pid || o.is_minimized().unwrap_or(false) {
                continue;
            }
            let title = o.title().unwrap_or_default();
            if title.trim().is_empty() {
                continue; // служебные прозрачные окна оболочки
            }
            let Ok(og) = geo(&o) else { continue };
            if o.z().unwrap_or(i32::MIN) > my_z && og.contains(sx, sy) {
                return Err(format!(
                    "точку перекрывает окно «{title}» ({}) — выведите выбранное окно наверх и сделайте новый screenshot",
                    o.app_name().unwrap_or_default()
                ));
            }
        }
        Ok(())
    }

    fn cursor_inside(&mut self, w: &Window) -> Result<(i32, i32), String> {
        let g = geo(w)?;
        let (cx, cy) = self.enigo()?.location().map_err(ie)?;
        if !g.contains(cx, cy) {
            return Err("курсор вне выбранного окна — укажите coordinate".into());
        }
        self.not_covered(w, cx, cy)?;
        Ok((cx, cy))
    }

    /// Принимает ли клавиши выбранное окно. macOS — именно это окно, а не любое окно приложения.
    fn focused(&self, w: &Window) -> Result<bool, String> {
        #[cfg(target_os = "macos")]
        {
            let pid = self.target.as_ref().map(|t| t.pid).unwrap_or(0);
            let key = |w: &Window| -> Result<_, String> {
                let g = geo(w)?;
                Ok(((g.x, g.y, g.w, g.h), w.title().unwrap_or_default()))
            };
            let mut siblings = vec![];
            for o in Window::all().map_err(es)? {
                if o.id().ok() != Some(self.tid()) && o.pid().ok() == Some(pid) {
                    // Окно могло закрыться, пока перебираем список.
                    if let Ok(k) = key(&o) {
                        siblings.push(k);
                    }
                }
            }
            crate::mac::focused_here(&crate::mac::focus(pid), &key(w)?, &siblings)
        }
        #[cfg(not(target_os = "macos"))]
        {
            Ok(w.is_focused().unwrap_or(false))
        }
    }

    fn front_for_mouse(&self, w: &Window) {
        if !self.focused(w).unwrap_or(false) {
            platform::bring_to_front(self.tid());
            std::thread::sleep(Duration::from_millis(120));
        }
    }

    fn ensure_keyboard(&mut self, w: &Window) -> Result<(), String> {
        if !self.focused(w)? {
            platform::bring_to_front(self.tid());
            std::thread::sleep(Duration::from_millis(150));
        }
        self.keyboard_here(w)
    }

    /// Проверка перед самим вводом и по ходу длинного ввода: стоп жив, клавиши примет выбранное
    /// окно, и это не окно входа и не поле пароля.
    fn keyboard_here(&self, w: &Window) -> Result<(), String> {
        self.stop.check()?;
        if !self.focused(w)? {
            return Err("окно не в фокусе: кликните внутри него (left_click) и повторите".into());
        }
        policy::typing_allowed(&self.cfg, &w.title().unwrap_or_default())?;
        #[cfg(target_os = "macos")]
        crate::mac::not_password(&crate::mac::focus(self.target.as_ref().map(|t| t.pid).unwrap_or(0)))?;
        #[cfg(not(target_os = "macos"))]
        if platform::focus_in_password_field(self.tid()) {
            return Err("фокус в поле пароля — пароль вводит человек, попросите пользователя".into());
        }
        Ok(())
    }

    fn with_mods(
        &mut self,
        mods: &str,
        f: impl FnOnce(&mut Enigo, &Stop) -> Result<(), String>,
    ) -> Result<(), String> {
        let mods: Vec<Key> = if mods.trim().is_empty() { vec![] } else { keys::combo(mods)? };
        if let Some(k) = mods.iter().find(|k| !keys::is_modifier(k)) {
            return Err(format!("в text для мыши допускаются только модификаторы, получено {k:?}"));
        }
        let stop = self.stop.clone();
        // Повторная проверка стопа прямо перед нажатием: между проверкой окна и вводом
        // (OCR, диалог одобрения) человек мог нажать стоп.
        stop.check()?;
        let en = self.enigo()?;
        let mut r = Ok(());
        for k in &mods {
            r = r.and_then(|_| en.key(*k, Direction::Press).map_err(ie));
        }
        let r = r.and_then(|_| f(en, &stop));
        for k in mods.iter().rev() {
            let _ = en.key(*k, Direction::Release);
        }
        r
    }

    // ---------- мышь ----------

    pub fn click(&mut self, button: &str, count: u32, at: Option<(f64, f64)>, mods: &str) -> R {
        let w = self.live()?;
        self.front_for_mouse(&w);
        let (pos, (gx, gy)) = match at {
            Some((x, y)) => {
                let p = self.to_screen(&w, x, y)?;
                (Some(p), p)
            }
            None => (None, self.cursor_inside(&w)?),
        };
        // Без распознавания текста не отличить безобидную точку от запретной — проверяем любую кнопку.
        if button == "left" || !cfg!(windows) {
            self.guard_click(&w, gx, gy)?;
            self.not_covered(&w, gx, gy)?; // пока шла проверка или вопрос, окно могли закрыть
        }
        let btn = match button {
            "right" => Button::Right,
            "middle" => Button::Middle,
            _ => Button::Left,
        };
        self.with_mods(mods, |en, _| {
            if let Some((x, y)) = pos {
                en.move_mouse(x, y, Coordinate::Abs).map_err(ie)?;
            }
            for i in 0..count {
                en.button(btn, Direction::Click).map_err(ie)?;
                if i + 1 < count {
                    std::thread::sleep(Duration::from_millis(40));
                }
            }
            Ok(())
        })?;
        Ok(Out::Text("OK".into()))
    }

    pub fn drag(&mut self, from: (f64, f64), to: (f64, f64), mods: &str) -> R {
        let w = self.live()?;
        self.front_for_mouse(&w);
        let (ax, ay) = self.to_screen(&w, from.0, from.1)?;
        let (bx, by) = self.to_screen(&w, to.0, to.1)?;
        self.guard_click(&w, ax, ay)?;
        self.not_covered(&w, ax, ay)?;
        self.with_mods(mods, |en, stop| {
            en.move_mouse(ax, ay, Coordinate::Abs).map_err(ie)?;
            en.button(Button::Left, Direction::Press).map_err(ie)?;
            let steps = 15;
            let r = (1..=steps).try_for_each(|i| {
                stop.check()?;
                let x = ax + (bx - ax) * i / steps;
                let y = ay + (by - ay) * i / steps;
                en.move_mouse(x, y, Coordinate::Abs).map_err(ie)?;
                std::thread::sleep(Duration::from_millis(12));
                Ok(())
            });
            // Кнопку отпускаем в любом случае, в том числе после стопа.
            let up = en.button(Button::Left, Direction::Release).map_err(ie);
            r.and(up)
        })?;
        Ok(Out::Text("OK".into()))
    }

    pub fn mouse_move(&mut self, at: (f64, f64)) -> R {
        let w = self.live()?;
        let (x, y) = self.to_screen(&w, at.0, at.1)?;
        self.stop.check()?;
        self.enigo()?.move_mouse(x, y, Coordinate::Abs).map_err(ie)?;
        Ok(Out::Text("OK".into()))
    }

    pub fn mouse_button(&mut self, down: bool) -> R {
        if !down && self.left_down {
            // Отпустить нажатую нами кнопку можно всегда, даже после стопа.
            self.release_button();
            return Ok(Out::Text("OK".into()));
        }
        let w = self.live()?;
        if down {
            let (cx, cy) = self.cursor_inside(&w)?;
            self.guard_click(&w, cx, cy)?;
            self.not_covered(&w, cx, cy)?;
            self.stop.check()?;
        }
        let dir = if down { Direction::Press } else { Direction::Release };
        self.enigo()?.button(Button::Left, dir).map_err(ie)?;
        self.left_down = down;
        Ok(Out::Text("OK".into()))
    }

    pub fn cursor_position(&mut self) -> R {
        let w = self.live()?;
        let g = geo(&w)?;
        let (cx, cy) = self.enigo()?.location().map_err(ie)?;
        let Some(s) = self.shot.as_ref() else { return Err("сначала сделайте screenshot".into()) };
        if !g.contains(cx, cy) {
            return Ok(Out::Text("Курсор вне выбранного окна.".into()));
        }
        let x = ((cx - g.x) as f64 * s.sent_w as f64 / g.w as f64).round();
        let y = ((cy - g.y) as f64 * s.sent_h as f64 / g.h as f64).round();
        Ok(Out::Text(format!("X={x}, Y={y}")))
    }

    pub fn scroll(&mut self, dir: &str, amount: f64, at: Option<(f64, f64)>, mods: &str) -> R {
        let w = self.live()?;
        let pos = match at {
            Some((x, y)) => Some(self.to_screen(&w, x, y)?),
            None => {
                self.cursor_inside(&w)?;
                None
            }
        };
        let a = (amount.round() as i32).clamp(1, 50);
        let (len, axis) = match dir {
            "up" => (-a, Axis::Vertical),
            "down" => (a, Axis::Vertical),
            "left" => (-a, Axis::Horizontal),
            "right" => (a, Axis::Horizontal),
            _ => return Err("scroll_direction: up, down, left или right".into()),
        };
        self.with_mods(mods, |en, _| {
            if let Some((x, y)) = pos {
                en.move_mouse(x, y, Coordinate::Abs).map_err(ie)?;
            }
            en.scroll(len, axis).map_err(ie)
        })?;
        Ok(Out::Text("OK".into()))
    }

    // ---------- клавиатура ----------

    pub fn type_text(&mut self, text: &str) -> R {
        let w = self.live()?;
        self.ensure_keyboard(&w)?;
        policy::text_allowed(text)?;
        if text.contains(['\n', '\r']) {
            self.guard_enter(&w)?;
        }
        self.keyboard_here(&w)?; // пока шла проверка или вопрос, фокус мог уйти
        #[cfg(windows)]
        {
            let stop = self.stop.clone();
            // Основной путь — вставка через буфер обмена: посимвольный ввод в приложениях
            // на WinUI (Блокнот Windows 11) искажал отдельные символы.
            if platform::paste_text(text)? {
                return Ok(Out::Text("OK".into()));
            }
            // В буфере картинка или файлы — не трогаем их, вводим посимвольно.
            // Переводы строк и табуляцию — клавишами, остальное — через SendInput.
            let parts = text.split_inclusive(['\n', '\t']);
            for part in parts {
                let (body, special) = match part.chars().last() {
                    Some('\n') => (&part[..part.len() - 1], Some(Key::Return)),
                    Some('\t') => (&part[..part.len() - 1], Some(Key::Tab)),
                    _ => (part, None),
                };
                let body = body.trim_end_matches('\r');
                platform::type_unicode(body, &stop)?;
                if let Some(k) = special {
                    self.enigo()?.key(k, Direction::Click).map_err(ie)?;
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            return Ok(Out::Text("OK".into()));
        }
        #[allow(unreachable_code)]
        for c in text.chars() {
            // macOS: перед каждым символом — то же окно и не поле пароля.
            #[cfg(target_os = "macos")]
            self.keyboard_here(&w)?;
            #[cfg(not(target_os = "macos"))]
            self.stop.check()?;
            let mut buf = [0u8; 4];
            self.enigo()?.text(c.encode_utf8(&mut buf)).map_err(ie)?;
            std::thread::sleep(Duration::from_millis(8));
        }
        Ok(Out::Text("OK".into()))
    }

    pub fn key(&mut self, combo: &str, repeat: f64) -> R {
        let w = self.live()?;
        self.ensure_keyboard(&w)?;
        let ks = keys::combo(combo)?;
        if ks.contains(&Key::Return) {
            self.guard_enter(&w)?;
        }
        let n = (repeat.round() as i32).clamp(1, 100);
        for i in 0..n {
            // Первое нажатие могло закрыть окно или перевести фокус в поле пароля.
            if i == 0 || cfg!(target_os = "macos") {
                self.keyboard_here(&w)?;
            } else {
                self.stop.check()?;
            }
            self.press(&ks)?;
            self.unpress(&ks);
            std::thread::sleep(Duration::from_millis(15));
        }
        Ok(Out::Text("OK".into()))
    }

    pub fn hold_key(&mut self, combo: &str, secs: f64) -> R {
        let w = self.live()?;
        self.ensure_keyboard(&w)?;
        let ks = keys::combo(combo)?;
        if ks.contains(&Key::Return) {
            self.guard_enter(&w)?;
        }
        self.keyboard_here(&w)?;
        let stop = self.stop.clone();
        self.press(&ks)?;
        let r = stop.sleep(secs.clamp(0.0, 300.0));
        self.unpress(&ks);
        r?;
        Ok(Out::Text("OK".into()))
    }

    /// Нажать клавиши по порядку; при ошибке отпустить уже нажатые.
    fn press(&mut self, ks: &[Key]) -> Result<(), String> {
        for (i, k) in ks.iter().enumerate() {
            if let Err(e) = self.enigo()?.key(*k, Direction::Press) {
                self.unpress(&ks[..i]);
                return Err(ie(e));
            }
        }
        Ok(())
    }

    fn unpress(&mut self, ks: &[Key]) {
        if let Ok(en) = self.enigo() {
            for k in ks.iter().rev() {
                let _ = en.key(*k, Direction::Release);
            }
        }
    }

    pub fn wait(&mut self, secs: f64) -> R {
        self.stop.check_start()?;
        self.stop.sleep(secs.clamp(0.0, 300.0))?;
        Ok(Out::Text("OK".into()))
    }

    pub fn focus_window(&mut self) -> R {
        let w = self.live()?;
        if platform::bring_to_front(self.tid()) || self.focused(&w).unwrap_or(false) {
            Ok(Out::Text("Окно на переднем плане.".into()))
        } else {
            Ok(Out::Text("На этой ОС окно активируется кликом по нему (left_click внутри окна).".into()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_limits() {
        assert_eq!(fit(1000, 800, 1568, 1_150_000), (1000, 800));
        let (w, h) = fit(3840, 2160, 1568, 1_150_000);
        assert!(w <= 1568 && (w * h) <= 1_160_000);
        let (w, h) = fit(2880, 1800, 1568, 1_150_000); // Retina 2x
        assert!(w <= 1568 && h < 1000);
    }

    #[test]
    fn only_target_window_under_point() {
        assert!(cover_verdict(7, Some(7)).is_ok());
        assert!(cover_verdict(7, Some(8)).is_err(), "другое окно, даже того же приложения");
        assert!(cover_verdict(7, None).is_err(), "неизвестно — отказ");
    }

    #[test]
    fn blocklist_without_ocr_refuses() {
        assert!(blocklist_blind("нет распознавания").unwrap_err().contains("список запретов"));
    }

    /// Нет отметки от потока стопа — любое действие отклоняется, окно при этом не отзывается.
    #[test]
    fn no_action_without_working_stop() {
        let mut p = Pilot::new(Config::default(), Arc::new(Stop::new()));
        for r in [p.wait(0.0), p.key("Return", 1.0), p.type_text("а"), p.click("left", 1, None, ""), p.screenshot()] {
            assert!(matches!(r, Err(e) if e == killswitch::NOT_ALIVE));
        }
    }
}
