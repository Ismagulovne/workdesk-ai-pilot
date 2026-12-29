//! macOS: разрешения, какое окно под точкой, где фокус клавиатуры, поле пароля, раскладка,
//! окно согласия. Общее правило: если узнать состояние не удалось — действие отклоняется.

use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSAlert, NSAlertSecondButtonReturn, NSAlertStyle, NSApplication, NSApplicationActivationPolicy, NSEvent,
    NSEventMask, NSModalPanelWindowLevel, NSModalResponse, NSScreen, NSWindow,
};
use objc2_foundation::{NSActivityOptions, NSPoint, NSProcessInfo, NSString};
use std::ffi::c_void;
use std::ptr::{null, null_mut, NonNull};

type CFTypeRef = *const c_void;
/// x, y, ширина, высота в точках; начало — левый верхний угол основного экрана.
pub type Frame = (i32, i32, u32, u32);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGPoint {
    x: f64,
    y: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGRect {
    origin: CGPoint,
    size: CGPoint,
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
    fn AXUIElementCopyAttributeValue(el: CFTypeRef, attr: CFTypeRef, out: *mut CFTypeRef) -> i32;
    fn AXUIElementSetAttributeValue(el: CFTypeRef, attr: CFTypeRef, v: CFTypeRef) -> i32;
    fn AXUIElementPerformAction(el: CFTypeRef, action: CFTypeRef) -> i32;
    fn AXUIElementSetMessagingTimeout(el: CFTypeRef, secs: f32) -> i32;
    fn AXUIElementGetTypeID() -> usize;
    fn AXValueGetTypeID() -> usize;
    fn AXValueGetValue(v: CFTypeRef, kind: u32, out: *mut c_void) -> u8;
    fn AXUIElementCreateSystemWide() -> CFTypeRef;
    fn CGEventCreate(source: CFTypeRef) -> CFTypeRef;
    fn CGEventCreateMouseEvent(source: CFTypeRef, kind: u32, at: CGPoint, button: u32) -> CFTypeRef;
    fn CGEventGetLocation(ev: CFTypeRef) -> CGPoint;
    fn CGEventSetFlags(ev: CFTypeRef, flags: u64);
    fn CGEventSetIntegerValueField(ev: CFTypeRef, field: u32, value: i64);
    fn CGEventPost(tap: u32, ev: CFTypeRef);
    fn CGMainDisplayID() -> u32;
    fn CGDisplayBounds(display: u32) -> CGRect;
    fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
}
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFRunLoopDefaultMode: CFTypeRef;
    static kCFBooleanTrue: CFTypeRef;
    fn CFRetain(v: CFTypeRef) -> CFTypeRef;
    fn CFArrayGetTypeID() -> usize;
    fn CFArrayGetCount(a: CFTypeRef) -> isize;
    fn CFArrayGetValueAtIndex(a: CFTypeRef, i: isize) -> CFTypeRef;
    fn CFRunLoopRunInMode(mode: CFTypeRef, secs: f64, one: u8) -> i32;
    fn CFEqual(a: CFTypeRef, b: CFTypeRef) -> u8;
    fn CFRelease(v: CFTypeRef);
    fn CFGetTypeID(v: CFTypeRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFBooleanGetTypeID() -> usize;
    fn CFBooleanGetValue(v: CFTypeRef) -> u8;
    fn CFDataGetBytePtr(v: CFTypeRef) -> *const c_void;
}
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFTypeDictionaryKeyCallBacks: [usize; 6];
    static kCFTypeDictionaryValueCallBacks: [usize; 5];
    fn CFNumberCreate(alloc: CFTypeRef, kind: isize, value: *const c_void) -> CFTypeRef;
    fn CFDictionaryCreate(
        alloc: CFTypeRef, keys: *const CFTypeRef, values: *const CFTypeRef, n: isize,
        key_cb: *const c_void, value_cb: *const c_void,
    ) -> CFTypeRef;
}
#[link(name = "Security", kind = "framework")]
extern "C" {
    static kSecGuestAttributePid: CFTypeRef;
    fn SecCodeCopyGuestWithAttributes(host: CFTypeRef, attrs: CFTypeRef, flags: u32, guest: *mut CFTypeRef) -> i32;
    fn SecRequirementCreateWithString(text: CFTypeRef, flags: u32, req: *mut CFTypeRef) -> i32;
    fn SecCodeCheckValidity(code: CFTypeRef, flags: u32, req: CFTypeRef) -> i32;
}
#[link(name = "Carbon", kind = "framework")]
extern "C" {
    static kTISPropertyUnicodeKeyLayoutData: CFTypeRef;
    fn IsSecureEventInputEnabled() -> u8;
    fn TISCopyCurrentKeyboardLayoutInputSource() -> CFTypeRef;
    fn TISGetInputSourceProperty(src: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
    fn LMGetKbdType() -> u8;
    fn UCKeyTranslate(
        layout: *const c_void, code: u16, action: u16, mods: u32, kbd: u32, opts: u32,
        dead: *mut u32, max: usize, len: *mut usize, out: *mut u16,
    ) -> i32;
}

/// Объект Core Foundation, которым владеем: освобождается сам.
struct Cf(CFTypeRef);
impl Drop for Cf {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) }
    }
}

// ---------- доверенные приложения ----------

/// Идентификатор пакета программы (например, com.apple.Notes). Имя окна и программы подделать
/// легко, идентификатор - вместе с подписью.
pub fn bundle_id(pid: u32) -> Option<String> {
    let app = objc2_app_kit::NSRunningApplication::runningApplicationWithProcessIdentifier(pid as i32)?;
    Some(app.bundleIdentifier()?.to_string())
}

/// Запущенная программа подписана Apple или разработчиком с сертификатом Apple (App Store,
/// Developer ID) и подпись цела. Самоподписанные (ad-hoc) не проходят. Не удалось проверить - нет.
pub fn signed_by_known_developer(pid: u32) -> bool {
    unsafe {
        let n = pid as i32;
        let num = CFNumberCreate(null(), 3 /* kCFNumberSInt32Type */, (&n as *const i32).cast());
        if num.is_null() {
            return false;
        }
        let num = Cf(num);
        let (keys, vals) = ([kSecGuestAttributePid], [num.0]);
        let attrs = CFDictionaryCreate(
            null(), keys.as_ptr(), vals.as_ptr(), 1,
            std::ptr::addr_of!(kCFTypeDictionaryKeyCallBacks).cast(),
            std::ptr::addr_of!(kCFTypeDictionaryValueCallBacks).cast(),
        );
        if attrs.is_null() {
            return false;
        }
        let attrs = Cf(attrs);
        let mut code: CFTypeRef = null();
        if SecCodeCopyGuestWithAttributes(null(), attrs.0, 0, &mut code) != 0 || code.is_null() {
            return false;
        }
        let code = Cf(code);
        let text = NSString::from_str("anchor apple generic"); // NSString и CFString - один объект
        let mut req: CFTypeRef = null();
        if SecRequirementCreateWithString(Retained::as_ptr(&text).cast(), 0, &mut req) != 0 || req.is_null() {
            return false;
        }
        let req = Cf(req);
        SecCodeCheckValidity(code.0, 0, req.0) == 0
    }
}

// ---------- разрешения ----------

/// «Универсальный доступ» — только проверка, без системного запроса.
pub fn accessibility_granted() -> bool {
    unsafe { AXIsProcessTrusted() != 0 }
}

/// Показать системный запрос «Универсальный доступ», если разрешения нет.
pub fn request_accessibility() -> bool {
    accessibility_granted() || device_query::DeviceState::checked_new().is_some()
}

pub fn screen_granted() -> bool {
    unsafe { CGPreflightScreenCaptureAccess() }
}

pub const NEED_SCREEN: &str = "Нет разрешения «Запись экрана», поэтому окна не видны. \
Попросите человека открыть Системные настройки → Конфиденциальность и безопасность → «Запись экрана и системного звука», \
включить программу, из которой запущен wdpilot (например, Терминал или Claude), и перезапустить её.";

pub const NEED_ACCESS: &str = "Чтобы нажимать и вводить текст, нужен «Универсальный доступ»: попросите человека открыть \
Системные настройки → Конфиденциальность и безопасность → «Универсальный доступ» и включить программу, \
из которой запущен wdpilot. До этого действия отклоняются.";

/// Без «Записи экрана» macOS не отдаёт названия окон, и список выходит пустым без объяснений.
pub fn need_screen(granted: bool) -> Result<(), String> {
    if granted { Ok(()) } else { Err(NEED_SCREEN.into()) }
}

/// Проверить «Запись экрана»; если её нет — один раз за запуск показать системный запрос.
pub fn ensure_screen() -> Result<(), String> {
    static ASK: std::sync::Once = std::sync::Once::new();
    let granted = screen_granted();
    if !granted {
        ASK.call_once(|| unsafe {
            CGRequestScreenCaptureAccess();
        });
    }
    need_screen(granted)
}

/// Попросить систему не усыплять фоновый процесс (App Nap): иначе опрос стоп-клавиши замедлится.
/// Сну самого компьютера это не мешает.
pub fn no_nap() {
    let act = NSProcessInfo::processInfo().beginActivityWithOptions_reason(
        NSActivityOptions::UserInitiatedAllowingIdleSystemSleep | NSActivityOptions::LatencyCritical,
        &NSString::from_str("wdpilot: stop key"),
    );
    std::mem::forget(act); // действует, пока жив процесс
}

/// Обработать накопившиеся уведомления системы. Между вызовами мы спим на чтении stdin, и без
/// этого раскладка и размер экрана остались бы такими, какими были при прошлом вызове.
fn pump() {
    const HANDLED_SOURCE: i32 = 4;
    for _ in 0..100 {
        if unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.0, 1) } != HANDLED_SOURCE {
            break;
        }
    }
}

// ---------- мышь ----------

pub const LEFT: u32 = 0;
pub const RIGHT: u32 = 1;
pub const MIDDLE: u32 = 2;

pub fn cursor() -> Option<(i32, i32)> {
    let ev = unsafe { CGEventCreate(null()) };
    if ev.is_null() {
        return None;
    }
    let p = unsafe { CGEventGetLocation(Cf(ev).0) };
    Some((p.x.floor() as i32, p.y.floor() as i32))
}

/// Флаги зажатых модификаторов для события мыши.
pub fn flags(mods: &[enigo::Key]) -> u64 {
    use enigo::Key;
    mods.iter().fold(0, |f, k| {
        f | match k {
            Key::Shift => 0x2_0000,
            Key::Control => 0x4_0000,
            Key::Alt => 0x8_0000,
            Key::Meta => 0x10_0000,
            _ => 0,
        }
    })
}

fn post(kind: u32, button: u32, x: i32, y: i32, nth: i64, flags: u64) -> bool {
    const CLICK_STATE: u32 = 1;
    let at = CGPoint { x: x as f64 + 0.5, y: y as f64 + 0.5 };
    let ev = unsafe { CGEventCreateMouseEvent(null(), kind, at, button) };
    if ev.is_null() {
        return false;
    }
    let ev = Cf(ev);
    unsafe {
        CGEventSetIntegerValueField(ev.0, CLICK_STATE, nth);
        CGEventSetFlags(ev.0, flags);
        CGEventPost(0, ev.0);
    }
    true
}

/// Нажать или отпустить кнопку ровно в проверенной точке. Библиотека ввода берёт для этого текущее
/// положение курсора, а оно могло измениться. `nth` — номер клика: 2 — двойной.
pub fn button(b: u32, down: bool, x: i32, y: i32, nth: i64, flags: u64) -> bool {
    let kind = match (b, down) {
        (LEFT, true) => 1,
        (LEFT, false) => 2,
        (RIGHT, true) => 3,
        (RIGHT, false) => 4,
        (_, true) => 25,
        (_, false) => 26,
    };
    post(kind, b, x, y, nth, flags)
}

/// Рамки всех включённых экранов (x, y, ширина, высота) в координатах мыши.
pub fn display_rects() -> Vec<(i32, i32, i32, i32)> {
    let mut ids = [0u32; 16];
    let mut n = 0u32;
    if unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) } != 0 {
        return vec![];
    }
    ids[..(n as usize).min(ids.len())]
        .iter()
        .map(|&d| {
            let b = unsafe { CGDisplayBounds(d) };
            (b.origin.x as i32, b.origin.y as i32, b.size.x as i32, b.size.y as i32)
        })
        .collect()
}

/// Переместить курсор; `drag` — с нажатой левой кнопкой.
pub fn move_to(x: i32, y: i32, drag: bool, flags: u64) -> bool {
    post(if drag { 6 } else { 5 }, LEFT, x, y, 0, flags)
}

// ---------- окно под точкой ----------

/// Номер окна, которое получит нажатие в этой точке. Спрашиваем саму систему: она пропускает
/// окна, прозрачные для мыши (Dock и Центр уведомлений растянуты на весь экран).
pub fn window_at(x: i32, y: i32) -> Option<u32> {
    let mtm = MainThreadMarker::new()?;
    // У Cocoa начало координат внизу основного экрана, у снимков и мыши — вверху.
    let h = unsafe { CGDisplayBounds(CGMainDisplayID()) }.size.y;
    pump();
    let screens = NSScreen::screens(mtm);
    // NSWindow считает от своей, сохранённой высоты экрана. Разошлись — проверили бы другую точку.
    if h <= 0.0 || screens.is_empty() || (screens.objectAtIndex(0).frame().size.height - h).abs() > 0.5 {
        return None;
    }
    // Середина точки: на границе система относит её к соседнему окну.
    let p = NSPoint::new(x as f64 + 0.5, h - y as f64 - 0.5);
    let n = NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(p, 0, mtm);
    u32::try_from(n).ok().filter(|n| *n != 0)
}

// ---------- фокус и поля паролей ----------

/// Ответ системы на вопрос об одном свойстве.
enum Attr {
    Value(Cf),
    /// Свойства у элемента нет — это нормальный ответ.
    Absent,
    Failed,
}

const AX_ATTRIBUTE_UNSUPPORTED: i32 = -25205;
const AX_NO_VALUE: i32 = -25212;

fn attr(el: &Cf, name: &str) -> Attr {
    let key = NSString::from_str(name); // NSString и CFString — один и тот же объект
    let mut out: CFTypeRef = null();
    let e = unsafe { AXUIElementCopyAttributeValue(el.0, Retained::as_ptr(&key).cast(), &mut out) };
    match e {
        0 if !out.is_null() => Attr::Value(Cf(out)),
        AX_NO_VALUE | AX_ATTRIBUTE_UNSUPPORTED => Attr::Absent,
        _ => Attr::Failed,
    }
}

fn element(a: Attr) -> Option<Cf> {
    match a {
        Attr::Value(v) if unsafe { CFGetTypeID(v.0) == AXUIElementGetTypeID() } => Some(v),
        _ => None,
    }
}

fn string(v: &Cf) -> Option<String> {
    if unsafe { CFGetTypeID(v.0) != CFStringGetTypeID() } {
        return None;
    }
    Some(unsafe { &*v.0.cast::<NSString>() }.to_string())
}

fn pair(a: Attr, kind: u32) -> Option<CGPoint> {
    let Attr::Value(v) = a else { return None };
    if unsafe { CFGetTypeID(v.0) != AXValueGetTypeID() } {
        return None;
    }
    let mut p = CGPoint::default();
    (unsafe { AXValueGetValue(v.0, kind, (&mut p as *mut CGPoint).cast()) } != 0).then_some(p)
}

/// Что известно о клавиатурном вводе в приложении.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Focus {
    /// Приложение на переднем плане; None — узнать не удалось.
    pub frontmost: Option<bool>,
    /// Клавиши получает именно элемент этого приложения, а не панель поверх него (Spotlight и
    /// подобные не уводят приложение с переднего плана). None — узнать не удалось.
    pub owns_keys: Option<bool>,
    /// Окно с фокусом: рамка и название.
    pub window: Option<(Frame, String)>,
    /// Роль элемента с фокусом.
    pub role: Option<String>,
    /// Подроль: Ok(None) — её нет, Err — узнать не удалось.
    pub subrole: Option<Result<Option<String>, ()>>,
    /// Система включила защищённый ввод (так делают поля паролей, в том числе в браузерах).
    pub secure_input: bool,
}

/// Рамка и название окна.
fn frame_title(w: &Cf) -> Option<(Frame, String)> {
    let (p, s) = (pair(attr(w, "AXPosition"), 1)?, pair(attr(w, "AXSize"), 2)?);
    let title = match attr(w, "AXTitle") {
        Attr::Value(v) => string(&v).unwrap_or_default(),
        _ => String::new(),
    };
    Some(((p.x as i32, p.y as i32, s.x as u32, s.y as u32), title))
}

// ---------- вывод окна вперёд ----------

/// Вывести вперёд именно это окно приложения. false - окно не найдено однозначно, приложение не
/// ответило или человек сейчас вводит пароль в другом месте.
/// `go` - жив ли стоп: спрашиваем перед каждым действием, пока приложение отвечало, всё могло измениться.
pub fn raise(pid: u32, target: &(Frame, String), go: &dyn Fn() -> bool) -> bool {
    let go = || go() && may_take_keys(secure_input(), || false);
    if !go() {
        return false;
    }
    let app = unsafe { AXUIElementCreateApplication(pid as i32) };
    if app.is_null() {
        return false;
    }
    let app = Cf(app);
    limit_waiting();
    let Attr::Value(list) = attr(&app, "AXWindows") else { return false };
    if unsafe { CFGetTypeID(list.0) != CFArrayGetTypeID() } {
        return false;
    }
    let windows: Vec<Cf> = (0..unsafe { CFArrayGetCount(list.0) })
        .map(|i| Cf(unsafe { CFRetain(CFArrayGetValueAtIndex(list.0, i)) }))
        .collect();
    let known: Vec<_> = windows.iter().map(frame_title).collect();
    let Some(i) = pick(&known, target) else { return false };
    let name = |s: &str| NSString::from_str(s);
    let (up, front) = (name("AXRaise"), name("AXFrontmost"));
    unsafe {
        // Сначала окно, потом программа: иначе на миг вперёд вышло бы другое её окно.
        go()
            && AXUIElementPerformAction(windows[i].0, Retained::as_ptr(&up).cast()) == 0
            && go()
            && AXUIElementSetAttributeValue(app.0, Retained::as_ptr(&front).cast(), kCFBooleanTrue) == 0
    }
}

/// Система включила защищённый ввод: где-то набирают пароль.
pub fn secure_input() -> bool {
    unsafe { IsSecureEventInputEnabled() != 0 }
}

/// Можно ли вывести окно вперёд или нажать в нём мышью (это тоже выводит вперёд). Пока человек
/// набирает пароль в другом месте - нельзя: конец пароля попал бы в выбранное окно.
/// `already_here` - медленный вопрос к приложению, без защищённого ввода его не задаём.
pub fn may_take_keys(secure_input: bool, already_here: impl FnOnce() -> bool) -> bool {
    !secure_input || already_here()
}

pub fn password_refusal(unknown: bool) -> &'static str {
    if unknown {
        "не удалось проверить, в каком окне вводят пароль - попросите человека закончить ввод пароля и повторите"
    } else {
        "человек сейчас вводит пароль в другом окне - подождите и повторите"
    }
}

/// Не ждать зависшее приложение дольше секунды. Срок, заданный общему элементу, действует на все.
fn limit_waiting() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let sys = AXUIElementCreateSystemWide();
        if !sys.is_null() {
            AXUIElementSetMessagingTimeout(Cf(sys).0, 1.0);
        }
    });
}

/// Какое из окон приложения - выбранное: по рамке, а если таких несколько - ещё и по названию.
fn pick(windows: &[Option<(Frame, String)>], target: &(Frame, String)) -> Option<usize> {
    let one = |title: bool| {
        let mut it = windows.iter().enumerate().filter(|(_, w)| {
            w.as_ref().is_some_and(|w| same(w.0, target.0) && (!title || w.1 == target.1))
        });
        match (it.next(), it.next()) {
            (Some((i, _)), None) => Some(i),
            _ => None,
        }
    };
    // Рамку какого-то окна узнать не удалось - выбранным может быть и оно, тогда решает название.
    let unknown = windows.iter().any(Option::is_none);
    if unknown { one(true) } else { one(false).or_else(|| one(true)) }
}

pub fn focus(pid: u32) -> Focus {
    let mut f = Focus { secure_input: secure_input(), ..Focus::default() };
    limit_waiting();
    let app = unsafe { AXUIElementCreateApplication(pid as i32) };
    if app.is_null() {
        return f;
    }
    let app = Cf(app);
    if let Attr::Value(v) = attr(&app, "AXFrontmost") {
        if unsafe { CFGetTypeID(v.0) == CFBooleanGetTypeID() } {
            f.frontmost = Some(unsafe { CFBooleanGetValue(v.0) } != 0);
        }
    }
    if let Some(w) = element(attr(&app, "AXFocusedWindow")) {
        f.window = frame_title(&w);
    }
    if let Some(el) = element(attr(&app, "AXFocusedUIElement")) {
        let sys = unsafe { AXUIElementCreateSystemWide() };
        if !sys.is_null() {
            let sys = Cf(sys);
            f.owns_keys = element(attr(&sys, "AXFocusedUIElement")).map(|e| unsafe { CFEqual(e.0, el.0) } != 0);
        }
        if let Attr::Value(v) = attr(&el, "AXRole") {
            f.role = string(&v);
        }
        f.subrole = Some(match attr(&el, "AXSubrole") {
            Attr::Value(v) => string(&v).map(Some).ok_or(()),
            Attr::Absent => Ok(None),
            Attr::Failed => Err(()),
        });
    }
    f.secure_input |= secure_input(); // пока приложение отвечало, человек мог начать вводить пароль
    f
}

pub const PASSWORD: &str = "фокус в поле пароля — пароль вводит человек, попросите пользователя";
pub const PASSWORD_UNKNOWN: &str = "ввод отклонён: не удалось проверить, не поле ли это пароля. \
Кликните в нужное поле и повторите; если не поможет - попросите человека ввести текст самому.";

/// Можно ли вводить: поле точно не парольное.
pub fn not_password(f: &Focus) -> Result<(), String> {
    const SECURE: &str = "AXSecureTextField";
    if f.secure_input || f.role.as_deref() == Some(SECURE) || matches!(&f.subrole, Some(Ok(Some(s))) if s == SECURE) {
        return Err(PASSWORD.into());
    }
    match (&f.role, &f.subrole) {
        (Some(_), Some(Ok(_))) => Ok(()),
        _ => Err(PASSWORD_UNKNOWN.into()),
    }
}

fn same(a: Frame, b: Frame) -> bool {
    let near = |p: i64, q: i64| (p - q).abs() <= 1;
    near(a.0 as i64, b.0 as i64) && near(a.1 as i64, b.1 as i64) && near(a.2 as i64, b.2 as i64) && near(a.3 as i64, b.3 as i64)
}

pub const FOCUS_UNKNOWN: &str = "ввод отклонён: не удалось определить, какое окно сейчас принимает клавиши";

/// Принимает ли клавиши именно выбранное окно. `siblings` — другие окна того же приложения.
pub fn focused_here(f: &Focus, target: &(Frame, String), siblings: &[(Frame, String)]) -> Result<bool, String> {
    match f.frontmost {
        Some(true) => {}
        Some(false) => return Ok(false),
        None => return Err(FOCUS_UNKNOWN.into()),
    }
    match f.owns_keys {
        Some(true) => {}
        Some(false) => return Ok(false),
        None => return Err(FOCUS_UNKNOWN.into()),
    }
    let Some((frame, title)) = &f.window else { return Err(FOCUS_UNKNOWN.into()) };
    if !same(*frame, target.0) {
        return Ok(false);
    }
    // Два окна приложения ровно друг над другом: различаем по названию, иначе — отказ.
    let twins: Vec<_> = siblings.iter().filter(|s| same(s.0, target.0)).collect();
    if twins.is_empty() {
        return Ok(true);
    }
    match (*title == target.1, twins.iter().any(|t| t.1 == *title)) {
        (true, false) => Ok(true),
        (false, true) => Ok(false),
        _ => Err(FOCUS_UNKNOWN.into()),
    }
}

/// Впереди ли выбранное окно. Мягче `focused_here`: не все приложения сообщают, какое поле
/// принимает клавиши, для мыши это и не нужно. Для ввода с клавиатуры не годится.
pub fn in_front(f: Focus, target: &(Frame, String), siblings: &[(Frame, String)]) -> bool {
    let f = Focus { owns_keys: f.owns_keys.or(Some(true)), ..f };
    focused_here(&f, target, siblings).unwrap_or(false)
}

// ---------- раскладка ----------

/// Клавиша текущей раскладки: код и нужен ли Shift.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hit {
    pub code: u16,
    pub shift: bool,
}

/// Клавиша, которая даёт этот символ. `shortcut` — сочетание с Command или Control: в русской
/// и казахской раскладках оно работает по латинским буквам. None — такой клавиши нет.
pub fn layout_key(c: char, shortcut: bool) -> Option<Hit> {
    MainThreadMarker::new()?; // раскладку можно спрашивать только из главного потока
    pump();
    unsafe {
        let src = TISCopyCurrentKeyboardLayoutInputSource();
        if src.is_null() {
            return None;
        }
        let src = Cf(src);
        let data = TISGetInputSourceProperty(src.0, kTISPropertyUnicodeKeyLayoutData);
        if data.is_null() {
            return None;
        }
        let layout = CFDataGetBytePtr(data);
        let kbd = LMGetKbdType() as u32;
        find_key(c, shortcut, |code, mods| {
            let (mut dead, mut n, mut out) = (0u32, 0usize, [0u16; 4]);
            let e = UCKeyTranslate(layout, code, 3, mods, kbd, 1, &mut dead, out.len(), &mut n, out.as_mut_ptr());
            (e == 0).then(|| String::from_utf16_lossy(&out[..n.min(4)]))
        })
    }
}

/// Поиск клавиши; `tr(код, модификаторы)` — что печатает клавиша (1 — с Command, 2 — с Shift).
pub fn find_key(c: char, shortcut: bool, tr: impl Fn(u16, u32) -> Option<String>) -> Option<Hit> {
    let want = c.to_string();
    let find = |mods: u32| (0u16..128).find(|k| tr(*k, mods).as_deref() == Some(want.as_str()));
    let hit = |code: u16, shift: bool| Hit { code, shift };
    if shortcut {
        if let Some(k) = find(1) {
            return Some(hit(k, false));
        }
        // «й» с Command - это клавиша Q, то есть «Завершить». Букву, которой в сочетаниях нет, не подменяем.
        if !c.is_ascii() {
            return None;
        }
    }
    find(0).map(|k| hit(k, false)).or_else(|| find(2).map(|k| hit(k, true)))
}

// ---------- окно согласия ----------

/// Кнопки в порядке добавления: первая — основная (Enter). Согласие — только вторая.
const BUTTONS: [(&str, &str); 2] = [("Нет", "\r"), ("Да", "")];
const ESC: u16 = 53;

fn is_yes(r: NSModalResponse) -> bool {
    r == NSAlertSecondButtonReturn
}

fn build(title: &str, text: &str, mtm: MainThreadMarker) -> Retained<NSAlert> {
    let a = NSAlert::new(mtm);
    a.setAlertStyle(NSAlertStyle::Warning);
    a.setMessageText(&NSString::from_str(title));
    a.setInformativeText(&NSString::from_str(text));
    for (name, key) in BUTTONS {
        a.addButtonWithTitle(&NSString::from_str(name)).setKeyEquivalent(&NSString::from_str(key));
    }
    a
}

/// Вопрос «Нет / Да». Enter, Esc, закрытие окна и любая ошибка — «Нет».
pub fn confirm(title: &str, text: &str) -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let alert = build(title, text, mtm);
    let esc = block2::RcBlock::new(move |ev: NonNull<NSEvent>| -> *mut NSEvent {
        if unsafe { ev.as_ref() }.keyCode() == ESC {
            NSApplication::sharedApplication(mtm).abortModal();
            return null_mut();
        }
        ev.as_ptr()
    });
    let monitor = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &esc) };
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
    let w = alert.window();
    w.setLevel(NSModalPanelWindowLevel);
    w.orderFrontRegardless();
    let r = alert.runModal();
    w.orderOut(None);
    if let Some(m) = monitor {
        unsafe { NSEvent::removeMonitor(&m) };
    }
    is_yes(r)
}

/// Для самопроверки: собрать окно согласия, не показывая, и убедиться, что Enter — «Нет».
pub fn consent_default_is_no() -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    let _app = NSApplication::sharedApplication(mtm);
    let a = build("проверка", "проверка", mtm);
    a.layout();
    let b = a.buttons();
    b.len() == 2
        && b.objectAtIndex(0).title().to_string() == "Нет"
        && b.objectAtIndex(0).keyEquivalent().to_string() == "\r"
        && b.objectAtIndex(1).title().to_string() == "Да"
        && b.objectAtIndex(1).keyEquivalent().to_string().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: Frame = (100, 100, 600, 400);

    fn text_area() -> Focus {
        Focus {
            frontmost: Some(true),
            owns_keys: Some(true),
            window: Some((DOC, "Документ 1".into())),
            role: Some("AXTextArea".into()),
            subrole: Some(Ok(None)),
            secure_input: false,
        }
    }

    #[test]
    fn password_fields_refused() {
        assert!(not_password(&text_area()).is_ok());
        let secure = Focus { role: Some("AXTextField".into()), subrole: Some(Ok(Some("AXSecureTextField".into()))), ..text_area() };
        assert_eq!(not_password(&secure), Err(PASSWORD.into()));
        assert_eq!(not_password(&Focus { secure_input: true, ..text_area() }), Err(PASSWORD.into()));
    }

    #[test]
    fn unknown_field_refused() {
        for f in [
            Focus { role: None, ..text_area() },
            Focus { subrole: None, ..text_area() },
            Focus { subrole: Some(Err(())), ..text_area() },
            Focus::default(),
        ] {
            assert_eq!(not_password(&f), Err(PASSWORD_UNKNOWN.into()), "{f:?}");
        }
    }

    #[test]
    fn focus_is_per_window() {
        let me = (DOC, "Документ 1".to_string());
        let other = ((300, 200, 600, 400), "Документ 2".to_string());
        assert_eq!(focused_here(&text_area(), &me, &[other.clone()]), Ok(true));
        // То же приложение впереди, но клавиши принимает соседний документ.
        let f = Focus { window: Some(other.clone()), ..text_area() };
        assert_eq!(focused_here(&f, &me, &[other]), Ok(false));
        assert_eq!(focused_here(&Focus { frontmost: Some(false), ..text_area() }, &me, &[]), Ok(false));
        assert!(focused_here(&Focus { frontmost: None, ..text_area() }, &me, &[]).is_err());
        // Поверх открыт Spotlight: приложение впереди, но клавиши уходят не ему.
        assert_eq!(focused_here(&Focus { owns_keys: Some(false), ..text_area() }, &me, &[]), Ok(false));
        assert!(focused_here(&Focus { owns_keys: None, ..text_area() }, &me, &[]).is_err());
        assert!(in_front(Focus { owns_keys: None, ..text_area() }, &me, &[]), "приложение не назвало поле ввода");
        assert!(!in_front(Focus { owns_keys: Some(false), ..text_area() }, &me, &[]));
        assert!(!in_front(Focus { frontmost: None, ..text_area() }, &me, &[]));
        assert!(focused_here(&Focus { window: None, ..text_area() }, &me, &[]).is_err());
    }

    #[test]
    fn windows_exactly_on_top_of_each_other() {
        let me = (DOC, "Документ 1".to_string());
        let twin = (DOC, "Документ 2".to_string());
        assert_eq!(focused_here(&text_area(), &me, &[twin.clone()]), Ok(true));
        let f = Focus { window: Some(twin.clone()), ..text_area() };
        assert_eq!(focused_here(&f, &me, &[twin]), Ok(false));
        assert!(focused_here(&text_area(), &me, &[me.clone()]).is_err(), "одинаковые названия - не гадаем");
    }

    /// Русская раскладка в миниатюре: код 1 — «ы» (с Command — «s»), код 24 — «=», с Shift — «+».
    fn russian(code: u16, mods: u32) -> Option<String> {
        Some(match (code, mods) {
            (0, 1) => "a", (0, _) => "ф",
            (1, 1) => "s", (1, 2) => "Ы", (1, _) => "ы",
            (24, 2) => "+", (24, _) => "=",
            _ => "",
        }.to_string())
    }

    #[test]
    fn raises_only_the_chosen_window() {
        let other = (600, 300, 500, 300);
        let w = |f: Frame, t: &str| Some((f, t.to_string()));
        let me = (DOC, "a.txt".to_string());
        assert_eq!(pick(&[w(other, "a.txt"), w(DOC, "a.txt - изменён")], &me), Some(1));
        assert_eq!(pick(&[None, w(DOC, "b.txt")], &me), None, "выбранное окно не прочиталось - чужое не поднимаем");
        assert_eq!(pick(&[None, w(DOC, "a.txt")], &me), Some(1));
        assert_eq!(pick(&[w(DOC, "b.txt"), w(DOC, "a.txt")], &me), Some(1), "друг над другом - по названию");
        assert_eq!(pick(&[w(DOC, "a.txt"), w(DOC, "a.txt")], &me), None, "не различить - не гадаем");
        assert_eq!(pick(&[w(other, "a.txt"), None], &me), None);
        assert!(!may_take_keys(true, || false), "человек вводит пароль в другом окне");
        assert!(may_take_keys(true, || true));
        assert!(password_refusal(false).contains("в другом окне") && !password_refusal(true).contains("в другом окне"));
        assert!(may_take_keys(false, || panic!("лишний медленный вопрос перед кликом")));
    }

    #[test]
    fn layout_lookup() {
        assert_eq!(find_key('s', true, russian), Some(Hit { code: 1, shift: false }));
        assert_eq!(find_key('ы', false, russian), Some(Hit { code: 1, shift: false }));
        assert_eq!(find_key('+', false, russian), Some(Hit { code: 24, shift: true }));
        // Без Command клавиша «s» напечатала бы «ы».
        assert_eq!(find_key('s', false, russian), None);
        assert_eq!(find_key('ә', false, russian), None);
        assert_eq!(find_key('ы', true, russian), None, "cmd+ы не должно стать cmd+s");
    }

    #[test]
    fn only_yes_button_is_consent() {
        assert!(is_yes(1001));
        // 1000 — «Нет» (Enter), -1001 — прерывание (Esc), 0 и 1 — закрытие окна.
        for r in [1000, -1001, -1000, 0, 1, 1002] {
            assert!(!is_yes(r), "{r}");
        }
        assert_eq!(BUTTONS[0], ("Нет", "\r"));
        assert_eq!(BUTTONS[1], ("Да", ""));
    }

    #[test]
    fn hint_without_screen_permission() {
        assert_eq!(need_screen(false), Err(NEED_SCREEN.into()));
        assert!(need_screen(true).is_ok());
    }
}
