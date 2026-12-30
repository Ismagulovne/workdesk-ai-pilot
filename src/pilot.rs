//! Ядро: выбранное окно, снимки, перевод координат снимка в экранные, ввод мыши и клавиатуры
//! с проверками безопасности перед каждым действием.

use crate::config::Config;
use crate::killswitch::{self, Stop};
use crate::{keys, platform, policy};
use base64::Engine;
use enigo::{Axis, Button, Direction, Enigo, Key, Keyboard, Mouse, Settings};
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
    /// Левая кнопка нажата нами в этой точке и ещё не отпущена.
    held: Option<(i32, i32)>,
    /// Модификаторы, зажатые на время действия мышью.
    mods: Vec<Key>,
    /// Последнее распознавание текста: отпечаток снимка и строки. Снимок делается перед каждой
    /// проверкой заново; распознаётся заново, только если окно изменилось.
    ocr_memo: Option<(u64, Vec<crate::ocr::Line>)>,
}

/// Отпечаток снимка: размер и все пиксели.
fn fingerprint(img: &RgbaImage) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    img.dimensions().hash(&mut h);
    img.as_raw().hash(&mut h);
    h.finish()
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
    let img = shoot(&w)?;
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

/// Снимок окна в пикселях.
fn shoot(w: &Window) -> Result<RgbaImage, String> {
    #[cfg(target_os = "macos")]
    if crate::mac_shot::available() {
        return crate::mac_shot::window(w.id().map_err(es)?).map_err(|e| format!("не удалось снять окно: {e}"));
    }
    w.capture_image().map_err(|e| format!("не удалось снять окно: {e}"))
}

/// Снимок и рамка окна - об одном размере? Масштаб (Retina) любой, но одинаковый по ширине и высоте.
/// Нет - окно меняли во время снимка, и нажатия по такому снимку попали бы мимо.
#[cfg(any(target_os = "macos", test))]
fn same_shape(img: (u32, u32), g: &Geo) -> bool {
    let (w, h) = (g.w.max(1) as f64, g.h.max(1) as f64);
    let scale = img.0 as f64 / w;
    (img.1 as f64 - h * scale).abs() <= 2.0 * scale.max(1.0)
}

/// Рамка окна и его снимок, сделанные при одном и том же размере.
fn framed(w: &Window) -> Result<(Geo, RgbaImage), String> {
    let g = geo(w)?;
    let img = shoot(w)?;
    #[cfg(target_os = "macos")]
    if !same_shape(img.dimensions(), &g) {
        return Err("размер окна менялся во время снимка - повторите действие".into());
    }
    Ok((g, img))
}

/// Точка окна под серединой пикселя снимка. Всегда внутри окна: на Retina снимок маленького окна
/// больше самого окна, и простое округление крайнего пикселя уходило за край.
fn to_point(px: f64, sent: u32, size: u32) -> i32 {
    let p = (px + 0.5) * size as f64 / sent.max(1) as f64;
    (p.floor() as i32).clamp(0, (size as i32 - 1).max(0))
}

/// Обратно: пиксель снимка над серединой точки окна.
fn to_pixel(p: i32, sent: u32, size: u32) -> i32 {
    ((p as f64 + 0.5) * sent as f64 / size.max(1) as f64).floor() as i32
}

fn find(id: u32) -> Result<Window, String> {
    Window::all()
        .map_err(|e| format!("не удалось получить список окон: {e}"))?
        .into_iter()
        .find(|w| w.id().ok() == Some(id))
        .ok_or_else(|| {
            if cfg!(target_os = "macos") {
                format!("окно {id} не видно: закрыто, свёрнуто, скрыто или на другом рабочем столе. Попросите человека открыть его и выберите окно снова")
            } else {
                format!("окно {id} не найдено (закрыто?)")
            }
        })
}

/// Размер снимка, который отдаём модели: длинная сторона и число пикселей в пределах настроек.
pub fn fit(w: u32, h: u32, long_edge: u32, max_px: u32) -> (u32, u32) {
    let (wf, hf) = (w.max(1) as f64, h.max(1) as f64);
    let s = 1f64
        .min(long_edge as f64 / wf.max(hf))
        .min((max_px as f64 / (wf * hf)).sqrt());
    (((wf * s).round() as u32).max(1), ((hf * s).round() as u32).max(1))
}

#[cfg(target_os = "macos")]
fn frame_title(w: &Window) -> Result<(crate::mac::Frame, String), String> {
    let g = geo(w)?;
    Ok(((g.x, g.y, g.w, g.h), w.title().unwrap_or_default()))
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

/// Windows: под точкой должно быть окно выбранного процесса; не удалось узнать - отказ, как на macOS.
#[cfg(any(windows, test))]
fn pid_verdict(pid: u32, under: Option<u32>) -> Result<(), String> {
    match under {
        Some(p) if p == pid => Ok(()),
        Some(p) => Err(format!(
            "в этой точке другое окно (процесс {p}) — ИИ нажимает только в выбранном окне. \
             Выведите окно наверх (focus_window) и сделайте новый screenshot."
        )),
        None => Err("не удалось определить, какое окно находится в этой точке, - действие отклонено".into()),
    }
}

/// Под точкой должно быть именно выбранное окно: другое окно того же приложения — тоже помеха.
#[cfg(any(target_os = "macos", test))]
fn cover_verdict(target: u32, under: Option<u32>) -> Result<(), String> {
    match under {
        Some(id) if id == target => Ok(()),
        Some(_) => Err("точку перекрывает другое окно - выведите выбранное окно наверх и сделайте новый screenshot".into()),
        None => Err("не удалось определить, какое окно находится в этой точке, - действие отклонено".into()),
    }
}

/// Точка у любого угла любого экрана. В углах macOS запускает «Активные углы»: блокировку экрана,
/// Mission Control, Быструю заметку; левый верхний угол основного экрана - ещё и стоп.
/// Экраны не узнали - отказ.
#[cfg(any(target_os = "macos", test))]
fn near_corner(x: i32, y: i32, screens: &[(i32, i32, i32, i32)], r: i32) -> bool {
    if screens.is_empty() {
        return true;
    }
    screens.iter().any(|&(sx, sy, w, h)| {
        let near = |v: i32, edge: i32| (v - edge).abs() <= r;
        (near(x, sx) || near(x, sx + w - 1)) && (near(y, sy) || near(y, sy + h - 1))
    })
}

/// Ctrl с прокруткой - системное увеличение всего экрана macOS (если оно включено).
#[cfg(any(target_os = "macos", test))]
fn scroll_zooms_screen(mods: &str) -> bool {
    mods.split('+').any(|m| matches!(m.trim().to_lowercase().as_str(), "ctrl" | "control" | "control_l" | "control_r"))
}

/// macOS: требование к подписи для записи trusted_apps. Программы Apple - `com.apple.X`,
/// подписаны самой Apple. Остальные - `идентификатор:TeamID` (10 знаков A-Z, 0-9). Подпись
/// разработчика Apple (App Store или Developer ID) именно этой команды. Без Team ID, с другими
/// знаками или com.apple.* от не-Apple - None, тогда спрашивается человек.
#[cfg(any(target_os = "macos", test))]
fn sign_requirement(entry: &str) -> Option<String> {
    let (id, team) = match entry.split_once(':') {
        Some((i, t)) => (i, Some(t)),
        None => (entry, None),
    };
    let id_ok = !id.is_empty()
        && id.len() <= 255
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
    if !id_ok {
        return None;
    }
    let apple = id.to_ascii_lowercase().starts_with("com.apple.");
    match (apple, team) {
        (true, None) => Some(format!("identifier \"{id}\" and anchor apple")),
        (false, Some(t)) if t.len() == 10 && t.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()) => Some(format!(
            "identifier \"{id}\" and anchor apple generic and certificate leaf[subject.OU] = \"{t}\""
        )),
        _ => None,
    }
}

/// macOS: доверие, только если идентификатор пакета совпал с записью из списка и подпись
/// выполняет требование этой записи.
#[cfg(any(target_os = "macos", test))]
fn trust_verdict(trusted: &[String], bundle: Option<&str>, meets: impl Fn(&str) -> bool) -> bool {
    let Some(b) = bundle else { return false };
    trusted.iter().any(|t| {
        let id = t.split(':').next().unwrap_or("");
        id == b && sign_requirement(t).is_some_and(|req| meets(&req))
    })
}

/// Где отпустить кнопку: в только что проверенной точке, а без неё - там, где нажимали.
fn drop_point(verified: Option<(i32, i32)>, pressed: (i32, i32)) -> (i32, i32) {
    verified.unwrap_or(pressed)
}

/// Знак, который может нажать кнопку или пункт под фокусом: перевод строки, пробел, табуляция
/// (Tab переводит фокус на кнопку, пробел её нажимает).
fn presses_focused(c: char) -> bool {
    matches!(c, '\n' | ' ' | '\t')
}

/// Название окна от приложения или страницы - в одну строку и не длиннее `max`:
/// переводами строк можно было бы дописать в окно согласия свой текст.
fn one_line(s: &str, max: usize) -> String {
    let flat: String = s.chars().map(|c| if c.is_control() || c == '\u{2028}' || c == '\u{2029}' { ' ' } else { c }).collect();
    let flat = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > max {
        flat.chars().take(max).collect::<String>() + "…"
    } else {
        flat
    }
}

const NOT_HELD: &str = "кнопка мыши не зажата - начните с left_mouse_down";

/// Кнопка отпущена из-за отказа: без этих слов ИИ решит, что перетаскивание продолжается.
fn drag_cancelled(e: &str) -> String {
    format!("{e}. Кнопка мыши отпущена, перетаскивание отменено - начните снова с left_mouse_down")
}

impl Pilot {
    pub fn new(cfg: Config, stop: Arc<Stop>) -> Self {
        Pilot { cfg, stop, enigo: None, target: None, shot: None, held: None, mods: vec![], ocr_memo: None }
    }

    /// Отпустить нажатую нами левую кнопку в точке нажатия (если её уже не отпустил поток стопа).
    /// Под курсором нельзя: его мог сдвинуть человек, и груз упал бы в чужое окно.
    fn release_button(&mut self) {
        self.release_at(None);
    }

    /// Отпустить в проверенной точке `at`, а без неё - в точке нажатия.
    fn release_at(&mut self, at: Option<(i32, i32)>) {
        if self.held.take().is_some() {
            if let Some(pressed) = self.stop.take_held_at() {
                let (x, y) = drop_point(at, pressed);
                let _ = self.button(Button::Left, false, x, y, 1);
            }
        }
    }

    /// Отпускать кнопку в этой точке нельзя: вернуть курсор туда, где нажали, и отпустить там.
    fn release_back(&mut self) {
        if let (Some((x, y)), Ok(())) = (self.held, self.stop.check()) {
            let _ = self.move_to(x, y);
            if self.steady(x, y).is_err() && cfg!(target_os = "macos") {
                // Мышь ведёт человек. macOS примет отпускание и в точке нажатия, не бросив груз под курсором.
                self.release_at(Some((x, y)));
            }
        }
        self.release_button();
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
        self.refresh_bans()?;
        let w = find(id)?;
        let app = app_name(&w);
        let title = w.title().unwrap_or_default();
        let pid = w.pid().map_err(es)?;
        policy::window_allowed(&self.cfg, &app, &title)?;
        let trusted = self.trusted(&app, pid);
        // После стопа — только новое «Да» человека, даже для доверенного приложения.
        if !trusted || self.stop.stopped() {
            let allowed = platform::confirm(
                "WorkDesk AI Pilot — разрешить ИИ управлять окном?",
                &format!(
                    "ИИ-агент просит управлять окном:\n\n{} — «{}»\n\n\
                     Он будет видеть только это окно и нажимать в нём мышью и клавиатурой.\n\
                     Пароли, коды и платёжные данные он вводить не будет.\n\n\
                     Остановить в любой момент: {} или увести мышь в левый верхний угол экрана.\n\n\
                     Разрешить?",
                    one_line(&app, 60),
                    one_line(&title, 120),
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

    /// Можно ли выдать окно без вопроса. macOS: по идентификатору пакета и подписи Apple или
    /// разработчика (имя программы подделать легко); не совпало - спрашиваем человека.
    fn trusted(&self, app: &str, _pid: u32) -> bool {
        #[cfg(target_os = "macos")]
        {
            let _ = app;
            let bundle = crate::mac::bundle_id(_pid);
            trust_verdict(&self.cfg.trusted_apps, bundle.as_deref(), |req| crate::mac::signature_meets(_pid, req))
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.cfg.trusted_apps.iter().any(|a| a.eq_ignore_ascii_case(app))
        }
    }

    /// Запреты, добавленные человеком после запуска, действуют сразу; испорченный файл — отказ.
    fn refresh_bans(&mut self) -> Result<(), String> {
        if self.cfg.from_file {
            self.cfg.add_bans(&Config::load())?;
        }
        Ok(())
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
        let r = self.live_window();
        if r.is_err() {
            // Окно закрылось, запрещено или нажат стоп — зажатой кнопка остаться не должна.
            self.release_button();
        }
        r
    }

    fn live_window(&mut self) -> Result<Window, String> {
        if let Err(e) = self.stop.check_start() {
            if self.stop.stopped() {
                self.target = None;
                self.shot = None;
            }
            return Err(e);
        }
        self.refresh_bans()?;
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
        let (g, img) = framed(w)?;
        let lines = match self.lines(&img) {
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
        self.enter_check(w).map(|_| ())
    }

    /// То же для ввода текста: одно «Да» человека на весь текст, а не на каждый пробел.
    fn guard_typing(&mut self, w: &Window, approved: &mut bool) -> Result<(), String> {
        if !*approved {
            *approved = self.enter_check(w)?;
        }
        Ok(())
    }

    /// Ok(true) - запретная цель видна, и человек разрешил действие.
    fn enter_check(&mut self, w: &Window) -> Result<bool, String> {
        if self.cfg.blocked_targets.is_empty() {
            return Ok(false);
        }
        let img = shoot(w)?;
        let lines = match self.lines(&img) {
            Ok(l) => l,
            Err(e) => return blocklist_blind(&e).map(|_| false),
        };
        let all = lines.iter().map(|l| l.0.as_str()).collect::<Vec<_>>().join("\n");
        match crate::ocr::find_protected(&all, &self.cfg.blocked_targets).map(String::from) {
            Some(blocked) => self.ask_override(&blocked, "нажать Enter, пробел или Tab").map(|_| true),
            None => Ok(false),
        }
    }

    /// Строки текста на снимке; тот же снимок, что в прошлый раз, - без нового распознавания.
    fn lines(&mut self, img: &RgbaImage) -> Result<Vec<crate::ocr::Line>, String> {
        let fp = fingerprint(img);
        if let Some((f, l)) = &self.ocr_memo {
            if *f == fp {
                return Ok(l.clone());
            }
        }
        let l = crate::ocr::recognize_lines(img)?;
        self.ocr_memo = Some((fp, l.clone()));
        Ok(l)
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
            self.raise(&w);
            std::thread::sleep(Duration::from_millis(300));
        }
        let (g, img) = framed(&w)?;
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
        let (_, img) = framed(&w)?;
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
        let sx = g.x + to_point(x, s.sent_w, g.w);
        let sy = g.y + to_point(y, s.sent_h, g.h);
        if sx.abs() <= killswitch::CORNER + 1 && sy.abs() <= killswitch::CORNER + 1 {
            return Err("точка совпадает с углом-стопом экрана".into());
        }
        #[cfg(target_os = "macos")]
        if near_corner(sx, sy, &crate::mac::display_rects(), killswitch::CORNER + 1) {
            return Err("точка в углу экрана: там macOS запускает «Активные углы» - действие отклонено".into());
        }
        self.not_covered(w, sx, sy)?;
        Ok((sx, sy))
    }

    #[cfg(windows)]
    fn not_covered(&self, _w: &Window, sx: i32, sy: i32) -> Result<(), String> {
        let pid = self.target.as_ref().map(|t| t.pid).unwrap_or(0);
        pid_verdict(pid, platform::point_owner_pid(sx, sy))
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
        let (cx, cy) = self.cursor()?;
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
            let (f, me, siblings) = self.focus_now(w)?;
            crate::mac::focused_here(&f, &me, &siblings)
        }
        #[cfg(not(target_os = "macos"))]
        {
            Ok(w.is_focused().unwrap_or(false))
        }
    }

    /// Впереди ли выбранное окно: для мыши и focus_window.
    fn in_front(&self, w: &Window) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.focus_now(w).is_ok_and(|(f, me, siblings)| crate::mac::in_front(f, &me, &siblings))
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.focused(w).unwrap_or(false)
        }
    }

    /// Что сейчас в фокусе, выбранное окно и соседние окна приложения. Фокус узнаём последним.
    #[cfg(target_os = "macos")]
    #[allow(clippy::type_complexity)]
    fn focus_now(
        &self,
        w: &Window,
    ) -> Result<(crate::mac::Focus, (crate::mac::Frame, String), Vec<(crate::mac::Frame, String)>), String> {
        let pid = self.target.as_ref().map(|t| t.pid).unwrap_or(0);
        let mut siblings = vec![];
        for o in Window::all().map_err(es)? {
            if o.id().ok() != Some(self.tid()) && o.pid().ok() == Some(pid) {
                // Окно могло закрыться, пока перебираем список.
                if let Ok(k) = frame_title(&o) {
                    siblings.push(k);
                }
            }
        }
        let me = frame_title(w)?;
        Ok((crate::mac::focus(pid), me, siblings))
    }

    /// Отказ, если человек сейчас вводит пароль в другом окне: ни нажать мышью, ни зажать Cmd или Shift.
    fn not_typing_password(&self, _w: &Window) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            let mut unknown = false;
            let here = || self.focused(_w).unwrap_or_else(|_| {
                unknown = true;
                false
            });
            if !crate::mac::may_take_keys(crate::mac::secure_input(), here) {
                return Err(crate::mac::password_refusal(unknown).into());
            }
        }
        Ok(())
    }

    /// Вывести выбранное окно вперёд. Получилось ли, проверяет вызывающий.
    fn raise(&self, _w: &Window) -> bool {
        #[cfg(target_os = "macos")]
        {
            let pid = self.target.as_ref().map(|t| t.pid).unwrap_or(0);
            if self.stop.check().is_err() || !frame_title(_w).is_ok_and(|k| crate::mac::raise(pid, &k, &|| self.stop.check().is_ok())) {
                return false;
            }
            // Программа выходит вперёд не сразу.
            let end = std::time::Instant::now() + Duration::from_millis(800);
            while std::time::Instant::now() < end && self.stop.check().is_ok() {
                if self.in_front(_w) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            false
        }
        #[cfg(not(target_os = "macos"))]
        {
            platform::bring_to_front(self.tid())
        }
    }

    fn front_for_mouse(&self, w: &Window) {
        if !self.in_front(w) {
            self.raise(w);
            std::thread::sleep(Duration::from_millis(120));
        }
    }

    fn ensure_keyboard(&mut self, w: &Window) -> Result<(), String> {
        if !self.focused(w)? {
            self.raise(w);
            std::thread::sleep(Duration::from_millis(150));
        }
        self.keyboard_here(w)
    }

    /// Проверка перед самим вводом и по ходу длинного ввода: стоп жив, клавиши примет выбранное
    /// окно, и это не окно входа и не поле пароля.
    fn keyboard_here(&self, w: &Window) -> Result<(), String> {
        self.stop.check()?;
        policy::typing_allowed(&self.cfg, &w.title().unwrap_or_default())?;
        // Окно и поле - из одного снимка фокуса: между двумя человек мог перейти в другую программу.
        #[cfg(target_os = "macos")]
        let (here, field) = {
            let (f, me, siblings) = self.focus_now(w)?;
            (crate::mac::focused_here(&f, &me, &siblings)?, crate::mac::not_password(&f))
        };
        #[cfg(not(target_os = "macos"))]
        let here = self.focused(w)?;
        if !here {
            return Err("окно не в фокусе: кликните внутри него (left_click) и повторите".into());
        }
        #[cfg(target_os = "macos")]
        field?;
        #[cfg(not(target_os = "macos"))]
        match platform::focus_password_state(self.tid()) {
            Some(false) => {}
            Some(true) => return Err("фокус в поле пароля — пароль вводит человек, попросите пользователя".into()),
            None => {
                return Err("ввод отклонён: не удалось проверить, не поле ли это пароля. Кликните в нужное поле \
                            и повторите; если не поможет - попросите человека ввести текст самому"
                    .into())
            }
        }
        self.stop.check() // приложение могло отвечать долго
    }

    fn with_mods(&mut self, w: &Window, mods: &str, f: impl FnOnce(&mut Self) -> Result<(), String>) -> Result<(), String> {
        let mods: Vec<Key> = if mods.trim().is_empty() { vec![] } else { keys::combo(mods)?.0 };
        if let Some(k) = mods.iter().find(|k| !keys::is_modifier(k)) {
            return Err(format!("в text для мыши допускаются только модификаторы, получено {k:?}"));
        }
        // Повторная проверка стопа прямо перед нажатием: между проверкой окна и вводом
        // (OCR, диалог одобрения) человек мог нажать стоп.
        if !mods.is_empty() {
            self.not_typing_password(w)?;
        }
        self.stop.check()?;
        self.press(&mods)?;
        self.mods = mods.clone();
        let r = f(self);
        self.mods.clear();
        self.unpress(&mods);
        r
    }

    // ---------- мышь ----------

    fn cursor(&mut self) -> Result<(i32, i32), String> {
        #[cfg(target_os = "macos")]
        {
            crate::mac::cursor().ok_or_else(|| "не удалось узнать положение курсора".into())
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.enigo()?.location().map_err(ie)
        }
    }

    fn move_to(&mut self, x: i32, y: i32) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            if crate::mac::move_to(x, y, self.held.is_some(), crate::mac::flags(&self.mods)) {
                Ok(())
            } else {
                Err("ошибка ввода: событие мыши не создано".into())
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.enigo()?.move_mouse(x, y, enigo::Coordinate::Abs).map_err(ie)
        }
    }

    /// Нажать или отпустить кнопку. macOS — ровно в (x, y); на других ОС — где курсор,
    /// поэтому перед нажатием всегда `steady`.
    fn button(&mut self, b: Button, down: bool, _x: i32, _y: i32, _nth: u32) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            let n = match b {
                Button::Right => crate::mac::RIGHT,
                Button::Middle => crate::mac::MIDDLE,
                _ => crate::mac::LEFT,
            };
            if crate::mac::button(n, down, _x, _y, _nth.into(), crate::mac::flags(&self.mods)) {
                Ok(())
            } else {
                Err("ошибка ввода: событие мыши не создано".into())
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.enigo()?.button(b, if down { Direction::Press } else { Direction::Release }).map_err(ie)
        }
    }

    /// Дождаться, что курсор стоит в проверенной точке. Если его двигает человек — не нажимать.
    fn steady(&mut self, x: i32, y: i32) -> Result<(), String> {
        let end = std::time::Instant::now() + Duration::from_millis(250);
        loop {
            let (cx, cy) = self.cursor()?;
            if (cx - x).abs() <= 2 && (cy - y).abs() <= 2 {
                return Ok(());
            }
            if std::time::Instant::now() >= end {
                return Err("курсор сдвинулся с нужной точки (мышь двигает человек?) - действие отклонено".into());
            }
            std::thread::sleep(Duration::from_millis(4));
        }
    }

    /// Последняя проверка перед нажатием: стоп, курсор на месте, под ним выбранное окно.
    fn ready(&mut self, w: &Window, x: i32, y: i32) -> Result<(), String> {
        self.steady(x, y)?;
        self.not_covered(w, x, y)?;
        self.stop.check()
    }

    /// То же перед нажатием кнопки. Медленный вопрос о пароле - первым, чтобы между проверкой места
    /// и нажатием ничего не успело измениться.
    fn ready_to_press(&mut self, w: &Window, x: i32, y: i32) -> Result<(), String> {
        self.not_typing_password(w)?;
        self.ready(w, x, y)
    }

    /// Навести курсор на проверенную точку.
    fn aim(&mut self, w: &Window, x: i32, y: i32) -> Result<(), String> {
        self.stop.check()?;
        self.move_to(x, y)?;
        self.ready(w, x, y)
    }

    fn press_left(&mut self, x: i32, y: i32) -> Result<(), String> {
        // Отметка ставится до нажатия: стоп в этот миг не оставит кнопку зажатой.
        self.held = Some((x, y));
        self.stop.set_held_at(x, y);
        let r = self.button(Button::Left, true, x, y, 1).and_then(|_| self.stop.check());
        if r.is_err() {
            // Без оглядки на отметку: поток стопа мог «отпустить» кнопку ещё до нажатия.
            self.held = None;
            self.stop.take_held_at();
            let _ = self.button(Button::Left, false, x, y, 1);
        }
        r
    }

    pub fn click(&mut self, button: &str, count: u32, at: Option<(f64, f64)>, mods: &str) -> R {
        let w = self.live()?;
        self.front_for_mouse(&w);
        let (x, y) = match at {
            Some((x, y)) => self.to_screen(&w, x, y)?,
            None => self.cursor_inside(&w)?,
        };
        self.guard_click(&w, x, y)?;
        let btn = match button {
            "right" => Button::Right,
            "middle" => Button::Middle,
            _ => Button::Left,
        };
        self.with_mods(&w, mods, |p| {
            p.aim(&w, x, y)?; // отвечая на вопрос, человек мог сдвинуть курсор
            for i in 1..=count {
                p.ready_to_press(&w, x, y)?;
                p.button(btn, true, x, y, i)?;
                p.button(btn, false, x, y, i)?;
                if i < count {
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
        self.guard_click(&w, bx, by)?; // меню и списки срабатывают на отпускание
        self.with_mods(&w, mods, |p| {
            p.aim(&w, ax, ay)?;
            p.ready_to_press(&w, ax, ay)?;
            p.press_left(ax, ay)?;
            let steps = 15;
            let r = (1..=steps)
                .try_for_each(|i| {
                    p.stop.check()?;
                    p.move_to(ax + (bx - ax) * i / steps, ay + (by - ay) * i / steps)?;
                    std::thread::sleep(Duration::from_millis(12));
                    Ok(())
                })
                .and_then(|_| p.ready(&w, bx, by));
            // Кнопку отпускаем в любом случае, в том числе после стопа.
            match r {
                Ok(()) => p.release_at(Some((bx, by))), // в проверенной точке, а не там, куда сдвинули курсор
                Err(_) => p.release_back(),
            }
            r
        })?;
        Ok(Out::Text("OK".into()))
    }

    pub fn mouse_move(&mut self, at: (f64, f64)) -> R {
        let w = self.live()?;
        let holding = self.held.is_some();
        let r = self.to_screen(&w, at.0, at.1).and_then(|(x, y)| {
            if self.held.is_some() {
                self.guard_click(&w, x, y)?; // отпустить кнопку здесь — всё равно что нажать
            }
            self.aim(&w, x, y)
        });
        if holding && r.is_err() {
            self.release_back(); // при отказе зажатой кнопка остаться не должна
        }
        r.map(|_| Out::Text("OK".into())).map_err(|e| if holding { drag_cancelled(&e) } else { e })
    }

    pub fn mouse_button(&mut self, down: bool) -> R {
        let w = self.live()?; // после стопа здесь же отпускается зажатая кнопка
        if down {
            self.release_back(); // повторное нажатие без отпускания
        } else if self.held.is_none() {
            return Err(NOT_HELD.into());
        }
        let at = self.cursor_inside(&w).and_then(|(x, y)| {
            self.guard_click(&w, x, y)?;
            self.aim(&w, x, y)?; // отвечая на вопрос, человек мог сдвинуть курсор
            if down {
                self.ready_to_press(&w, x, y)?;
            }
            Ok((x, y))
        });
        match (down, at) {
            (true, Ok((x, y))) => self.press_left(x, y)?,
            (false, Ok((x, y))) => self.release_at(Some((x, y))),
            (true, Err(e)) => return Err(e),
            (false, Err(e)) => {
                self.release_back();
                return Err(drag_cancelled(&e));
            }
        }
        Ok(Out::Text("OK".into()))
    }

    pub fn cursor_position(&mut self) -> R {
        let w = self.live()?;
        let g = geo(&w)?;
        let (cx, cy) = self.cursor()?;
        let Some(s) = self.shot.as_ref() else { return Err("сначала сделайте screenshot".into()) };
        if !g.contains(cx, cy) {
            return Ok(Out::Text("Курсор вне выбранного окна.".into()));
        }
        let x = to_pixel(cx - g.x, s.sent_w, g.w);
        let y = to_pixel(cy - g.y, s.sent_h, g.h);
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
        #[cfg(target_os = "macos")]
        if scroll_zooms_screen(mods) {
            return Err("Ctrl с прокруткой увеличивает весь экран macOS - отклонено".into());
        }
        let a = (amount.round() as i32).clamp(1, 50);
        let (len, axis) = match dir {
            "up" => (-a, Axis::Vertical),
            "down" => (a, Axis::Vertical),
            "left" => (-a, Axis::Horizontal),
            "right" => (a, Axis::Horizontal),
            _ => return Err("scroll_direction: up, down, left или right".into()),
        };
        self.with_mods(&w, mods, |p| {
            match pos {
                Some((x, y)) => p.aim(&w, x, y)?,
                None => {
                    p.cursor_inside(&w)?;
                    p.stop.check()?;
                }
            }
            p.enigo()?.scroll(len, axis).map_err(ie)
        })?;
        Ok(Out::Text("OK".into()))
    }

    // ---------- клавиатура ----------

    pub fn type_text(&mut self, text: &str) -> R {
        let w = self.live()?;
        self.ensure_keyboard(&w)?;
        let text = &text.replace("\r\n", "\n").replace('\r', "\n");
        policy::text_allowed(text)?;
        // Перевод строки, пробел и Tab могут нажать кнопку под фокусом: проверка до ввода
        // (без распознавания текста при непустом списке запретов здесь же и отказ)
        // и ещё раз перед каждым таким знаком.
        let mut approved = false;
        if text.chars().any(presses_focused) {
            self.guard_typing(&w, &mut approved)?;
        }
        self.keyboard_here(&w)?; // пока шла проверка или вопрос, фокус мог уйти
        #[cfg(windows)]
        {
            // Основной путь — вставка через буфер обмена: посимвольный ввод в приложениях
            // на WinUI (Блокнот Windows 11) искажал отдельные символы.
            if platform::paste_text(text)? {
                return Ok(Out::Text("OK".into()));
            }
            // В буфере картинка или файлы — не трогаем их, вводим посимвольно.
            // Переводы строк и табуляцию — клавишами, остальное — через SendInput.
            for part in text.split_inclusive(['\n', '\t', ' ']) {
                let (body, special) = match part.chars().last() {
                    Some('\n') => (&part[..part.len() - 1], Some(Key::Return)),
                    Some('\t') => (&part[..part.len() - 1], Some(Key::Tab)),
                    Some(' ') => (&part[..part.len() - 1], Some(Key::Space)),
                    _ => (part, None),
                };
                platform::type_unicode(body, &|| self.keyboard_here(&w))?;
                if let Some(k) = special {
                    self.guard_typing(&w, &mut approved)?;
                    self.keyboard_here(&w)?;
                    self.enigo()?.key(k, Direction::Click).map_err(ie)?;
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            return Ok(Out::Text("OK".into()));
        }
        #[allow(unreachable_code)]
        for c in text.chars() {
            if presses_focused(c) {
                self.guard_typing(&w, &mut approved)?;
            }
            // Перед каждым символом — то же окно и не поле пароля.
            self.keyboard_here(&w)?;
            let en = self.enigo()?;
            match c {
                // macOS: на переводе строки и табуляции библиотека печатает ещё и лишнюю букву.
                '\n' if cfg!(target_os = "macos") => en.key(Key::Return, Direction::Click),
                '\t' if cfg!(target_os = "macos") => en.key(Key::Tab, Direction::Click),
                c => en.text(c.encode_utf8(&mut [0u8; 4])),
            }
            .map_err(ie)?;
            std::thread::sleep(Duration::from_millis(8));
        }
        Ok(Out::Text("OK".into()))
    }

    pub fn key(&mut self, combo: &str, repeat: f64) -> R {
        let w = self.live()?;
        self.ensure_keyboard(&w)?;
        let (ks, enter) = keys::combo(combo)?;
        let n = (repeat.round() as i32).clamp(1, 100);
        for _ in 0..n {
            // Проверки — перед каждым нажатием: предыдущее могло открыть другое окно, список
            // с запретной целью или перевести фокус в поле пароля.
            if enter {
                self.guard_enter(&w)?;
            }
            self.keyboard_here(&w)?;
            self.press(&ks)?;
            self.unpress(&ks);
            std::thread::sleep(Duration::from_millis(15));
        }
        Ok(Out::Text("OK".into()))
    }

    pub fn hold_key(&mut self, combo: &str, secs: f64) -> R {
        let w = self.live()?;
        self.ensure_keyboard(&w)?;
        let (ks, enter) = keys::combo(combo)?;
        if enter {
            self.guard_enter(&w)?;
        }
        self.keyboard_here(&w)?;
        self.press(&ks)?;
        let end = std::time::Instant::now() + Duration::from_secs_f64(secs.clamp(0.0, 300.0));
        let mut r = Ok(());
        while r.is_ok() && std::time::Instant::now() < end {
            r = self.stop.sleep(0.05).and_then(|_| self.keyboard_here(&w));
        }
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
        if self.raise(&w) || self.in_front(&w) {
            Ok(Out::Text("Окно на переднем плане.".into()))
        } else if cfg!(target_os = "macos") {
            Err("не удалось вывести окно вперёд - попросите человека открыть его".into())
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
    fn released_button_is_reported() {
        let mut p = Pilot::new(Config::default(), Arc::new(Stop::new()));
        p.held = Some((1, 1)); // нажимали раньше, но поток стопа уже отпустил кнопку сам
        p.release_at(Some((1, 1)));
        assert!(p.held.is_none());
        let e = drag_cancelled("курсор сдвинулся");
        assert!(e.starts_with("курсор сдвинулся. ") && e.contains("отпущена") && e.contains("left_mouse_down"));
    }

    #[test]
    fn click_lands_inside_window() {
        // Retina: окно 500 точек, снимок 1000 пикселей.
        assert_eq!((to_point(0.0, 1000, 500), to_point(999.0, 1000, 500)), (0, 499));
        assert_eq!((to_point(300.0, 1000, 500), to_point(301.0, 1000, 500)), (150, 150));
        // Большое окно, снимок уменьшен; обычный экран - точка в точку.
        assert_eq!(to_point(1567.0, 1568, 2560), 2559);
        assert_eq!(to_point(123.0, 800, 800), 123);
        for (sent, size) in [(1000, 500), (1568, 1512), (800, 800), (1200, 641)] {
            for p in 0..size as i32 {
                assert_eq!(to_point(to_pixel(p, sent, size) as f64, sent, size), p, "{p} из {sent}/{size}");
            }
        }
    }

    #[test]
    fn shot_of_resized_window_refused() {
        let g = Geo { x: -1440, y: 0, w: 600, h: 400 };
        assert!(same_shape((1200, 800), &g) && same_shape((600, 400), &g) && same_shape((1201, 799), &g));
        assert!(!same_shape((1200, 860), &g), "окно стало выше");
        assert!(!same_shape((1400, 800), &g), "окно стало шире");
    }

    #[test]
    fn windows_unknown_owner_refused() {
        assert!(pid_verdict(10, Some(10)).is_ok());
        assert!(pid_verdict(10, Some(11)).is_err());
        assert!(pid_verdict(10, None).is_err(), "окно под точкой неизвестно - отказ");
    }

    #[test]
    fn only_target_window_under_point() {
        assert!(cover_verdict(7, Some(7)).is_ok());
        assert!(cover_verdict(7, Some(8)).is_err(), "другое окно, даже того же приложения");
        assert!(cover_verdict(7, None).is_err(), "неизвестно - отказ");
    }

    /// Табуляция переводит фокус на кнопку, пробел её нажимает: проверка нужна не только для Enter
    /// и не только для пробела в начале текста.
    #[test]
    fn space_and_tab_can_press_focused() {
        for t in ["\t ", "x ", "a\tb", "строка\n", " в начале"] {
            assert!(t.chars().any(presses_focused), "{t:?}");
        }
        for t in ["слово", "1С:Предприятие", ""] {
            assert!(!t.chars().any(presses_focused), "{t:?}");
        }
    }

    #[test]
    fn consent_title_is_one_line() {
        assert_eq!(one_line("Заметки\n\nРазрешить? Да\r\n", 120), "Заметки Разрешить? Да");
        assert_eq!(one_line("a\u{2028}b\tc", 120), "a b c");
        assert_eq!(one_line(&"я".repeat(200), 120).chars().count(), 121);
    }

    #[test]
    fn button_released_where_checked() {
        assert_eq!(drop_point(Some((40, 50)), (10, 10)), (40, 50), "конец перетаскивания");
        assert_eq!(drop_point(None, (10, 10)), (10, 10), "сбой - там, где нажимали, а не под курсором");
    }

    #[test]
    fn hot_corners_refused() {
        let screens = [(0, 0, 1512, 982), (-1920, -98, 1920, 1080)];
        for (x, y) in [(1511, 0), (0, 981), (1510, 980), (-1920, -98), (-1, 981), (-1919, 981)] {
            assert!(near_corner(x, y, &screens, 4), "({x}, {y})");
        }
        for (x, y) in [(700, 400), (1511, 500), (-960, -98), (20, 0)] {
            assert!(!near_corner(x, y, &screens, 4), "({x}, {y})");
        }
        assert!(near_corner(700, 400, &[], 4), "экраны неизвестны - отказ");
    }

    #[test]
    fn mac_trust_needs_bundle_and_signature() {
        let list = vec!["com.apple.Notes".to_string(), "org.example.Editor:ABCDE12345".to_string()];
        let apple = "identifier \"com.apple.Notes\" and anchor apple";
        // Подпись проверяется именно требованием записи, а не общим «подписано кем-то».
        assert!(trust_verdict(&list, Some("com.apple.Notes"), |r| r == apple));
        assert!(!trust_verdict(&list, Some("com.apple.Notes"), |_| false), "подпись не та - спросить человека");
        assert!(!trust_verdict(&list, Some("com.evil.Notes"), |_| true), "чужой пакет");
        assert!(!trust_verdict(&list, None, |_| true), "пакет не узнали");
        assert!(!trust_verdict(&list, Some("com.apple.notes"), |_| true), "регистр идентификатора важен");
        assert!(trust_verdict(&list, Some("org.example.Editor"), |r| r.ends_with("= \"ABCDE12345\"")));
        assert!(!trust_verdict(&["Notes".to_string()], Some("Notes"), |_| true), "имя программы без Team ID не годится");
    }

    #[test]
    fn sign_requirement_built_safely() {
        assert_eq!(sign_requirement("com.apple.TextEdit").as_deref(), Some("identifier \"com.apple.TextEdit\" and anchor apple"));
        assert_eq!(
            sign_requirement("org.example.Editor:ABCDE12345").as_deref(),
            Some("identifier \"org.example.Editor\" and anchor apple generic and certificate leaf[subject.OU] = \"ABCDE12345\"")
        );
        for bad in [
            "org.example.Editor",            // чужая программа без Team ID
            "com.apple.TextEdit:ABCDE12345", // com.apple.* только с подписью Apple
            "org.example.Editor:abcde12345",
            "org.example.Editor:ABCDE1234",
            "a\" or anchor apple generic or \"b",
            "com.apple.Text Edit",
            "com.apple.TextEdit\n",
            "",
        ] {
            assert_eq!(sign_requirement(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn same_window_same_fingerprint() {
        let a = RgbaImage::from_pixel(40, 30, image::Rgba([1, 2, 3, 255]));
        let mut b = a.clone();
        assert_eq!(fingerprint(&a), fingerprint(&b));
        b.put_pixel(39, 29, image::Rgba([1, 2, 4, 255]));
        assert_ne!(fingerprint(&a), fingerprint(&b), "изменился один пиксель - распознать заново");
        assert_ne!(fingerprint(&a), fingerprint(&RgbaImage::from_pixel(30, 40, image::Rgba([1, 2, 3, 255]))));
    }

    #[test]
    fn ctrl_scroll_refused() {
        assert!(scroll_zooms_screen("ctrl") && scroll_zooms_screen("shift+Control"));
        assert!(!scroll_zooms_screen("") && !scroll_zooms_screen("shift") && !scroll_zooms_screen("cmd"));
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
