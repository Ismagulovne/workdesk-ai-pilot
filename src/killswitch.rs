//! Мгновенная остановка: Ctrl+Alt+Q (на Mac — Control+Option+Q) или мышь в левом верхнем углу
//! основного экрана. Флаг остаётся поднятым, пока пользователь заново не разрешит окно
//! в диалоге select_window.
//!
//! Поток стопа на каждом проходе оставляет отметку времени. Нет свежей отметки — стоп не работает,
//! и любое действие отклоняется: управлять окном без работающего стопа нельзя ни на одной ОС.

use device_query::{DeviceQuery, DeviceState, Keycode};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const CORNER: i32 = 3;

#[cfg(target_os = "macos")]
macro_rules! stop_keys { () => { "Control+Option+Q" }; }
#[cfg(not(target_os = "macos"))]
macro_rules! stop_keys { () => { "Ctrl+Alt+Q" }; }

pub const KEYS: &str = stop_keys!();

pub const STOPPED: &str = concat!(
    "Остановлено пользователем (", stop_keys!(), " или мышь в углу экрана). \
Управление окном отозвано. Прекратите действия и спросите человека, продолжать ли; \
продолжить можно только после нового разрешения (select_window)."
);

#[cfg(target_os = "macos")]
pub const NOT_ALIVE: &str = "Действие отклонено: стоп-клавиша сейчас не работает, а без неё управлять окном нельзя. \
Попросите человека включить «Универсальный доступ» (Системные настройки → Конфиденциальность и безопасность) \
для программы, из которой запущен wdpilot, и повторите.";
#[cfg(not(target_os = "macos"))]
pub const NOT_ALIVE: &str = "Действие отклонено: стоп-клавиша сейчас не работает, а без неё управлять окном нельзя. \
Попросите человека проверить доступ wdpilot к клавиатуре и мыши и повторите.";

const POLL: Duration = Duration::from_millis(40);
/// Сколько отметка считается свежей: около 12 проходов опроса.
const MAX_SILENCE: Duration = Duration::from_millis(500);
/// Сколько ждать отметку в начале действия (поток мог только что запуститься).
const START_WAIT: Duration = Duration::from_millis(1000);

pub struct Stop {
    flag: AtomicBool,
    /// Миллисекунды от `born` до последнего опроса клавиш и мыши; 0 — опроса ещё не было.
    beat: AtomicU64,
    born: Instant,
    /// Левая кнопка мыши сейчас удерживается нами: при стопе её отпускает сам поток стопа.
    held: AtomicBool,
    /// Где её нажали (x и y по 32 бита): отпускать там, а не под курсором человека.
    held_at: AtomicU64,
    /// Процесс завершается по сигналу: действия отклоняются, и новое «Да» этого не отменяет.
    quit: AtomicBool,
}

pub const QUITTING: &str = "wdpilot завершается: управление окном остановлено.";

fn pack(x: i32, y: i32) -> u64 {
    ((x as u32 as u64) << 32) | (y as u32 as u64)
}

fn unpack(v: u64) -> (i32, i32) {
    ((v >> 32) as u32 as i32, v as u32 as i32)
}

impl Stop {
    pub fn new() -> Self {
        Stop {
            flag: AtomicBool::new(false),
            beat: AtomicU64::new(0),
            born: Instant::now(),
            held: AtomicBool::new(false),
            held_at: AtomicU64::new(0),
            quit: AtomicBool::new(false),
        }
    }

    /// Левую кнопку нажимаем в (x, y).
    pub fn set_held_at(&self, x: i32, y: i32) {
        self.held_at.store(pack(x, y), Ordering::SeqCst);
        self.held.store(true, Ordering::SeqCst);
    }

    /// Забрать право отпустить кнопку и точку нажатия: получает только один из потоков.
    pub fn take_held_at(&self) -> Option<(i32, i32)> {
        self.held.swap(false, Ordering::SeqCst).then(|| unpack(self.held_at.load(Ordering::SeqCst)))
    }

    /// Сигнал завершения (SIGTERM, SIGHUP, SIGINT): остановить всё, как по стоп-клавише.
    /// От SIGKILL защиты нет: процесс исчезает сразу, и зажатое им отпустить некому.
    pub fn terminate(&self) {
        self.quit.store(true, Ordering::SeqCst);
        self.flag.store(true, Ordering::SeqCst);
    }

    pub fn quitting(&self) -> bool {
        self.quit.load(Ordering::SeqCst)
    }

    pub fn beat(&self) {
        self.beat.store((self.born.elapsed().as_millis() as u64).max(1), Ordering::SeqCst);
    }

    pub fn alive(&self) -> bool {
        let last = self.beat.load(Ordering::SeqCst);
        last != 0 && (self.born.elapsed().as_millis() as u64).saturating_sub(last) <= MAX_SILENCE.as_millis() as u64
    }

    /// Поднять флаг. true — если он не был поднят раньше.
    fn raise(&self) -> bool {
        !self.flag.swap(true, Ordering::SeqCst)
    }

    pub fn stopped(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    pub fn reset(&self) {
        if !self.quitting() {
            self.flag.store(false, Ordering::SeqCst);
        }
    }

    /// Можно ли действовать прямо сейчас: стоп не нажат и его поток жив.
    pub fn check(&self) -> Result<(), String> {
        if self.quitting() {
            return Err(QUITTING.into());
        }
        if self.stopped() {
            return Err(STOPPED.into());
        }
        if !self.alive() {
            return Err(NOT_ALIVE.into());
        }
        Ok(())
    }

    /// То же в начале действия: даём потоку время на первую отметку.
    pub fn check_start(&self) -> Result<(), String> {
        let end = Instant::now() + START_WAIT;
        while !self.stopped() && !self.alive() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        self.check()
    }

    /// Сон, прерываемый стопом.
    pub fn sleep(&self, secs: f64) -> Result<(), String> {
        let end = Instant::now() + Duration::from_secs_f64(secs.max(0.0));
        while Instant::now() < end {
            self.check()?;
            std::thread::sleep(Duration::from_millis(50).min(end.saturating_duration_since(Instant::now())));
        }
        self.check()
    }
}

/// Нажато ли сочетание стопа. На macOS клавиша Option приходит как LOption/ROption, а не LAlt/RAlt.
fn hotkey(keys: &[Keycode]) -> bool {
    let ctrl = keys.iter().any(|k| matches!(k, Keycode::LControl | Keycode::RControl));
    let alt = keys
        .iter()
        .any(|k| matches!(k, Keycode::LAlt | Keycode::RAlt | Keycode::LOption | Keycode::ROption));
    ctrl && alt && keys.contains(&Keycode::Q)
}

fn corner(x: i32, y: i32) -> bool {
    (-CORNER..=CORNER).contains(&x) && (-CORNER..=CORNER).contains(&y)
}

/// Доступ к клавиатуре и мыши. На macOS — только проверка: системный запрос показывает
/// select_window после согласия человека, а не запуск сервера.
fn open_device() -> Option<DeviceState> {
    #[cfg(windows)]
    {
        Some(DeviceState::new())
    }
    #[cfg(target_os = "macos")]
    {
        if crate::mac::accessibility_granted() { DeviceState::checked_new() } else { None }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        DeviceState::checked_new()
    }
}

/// Не отозвано ли разрешение во время работы (на других ОС отзывать нечего).
fn still_granted() -> bool {
    #[cfg(target_os = "macos")]
    {
        crate::mac::accessibility_granted()
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

/// Ждать доступ сколько нужно, затем опрашивать, пока он есть. Возвращается, когда доступ отозван.
fn watch<D>(
    stop: &Stop,
    open: impl Fn() -> Option<D>,
    granted: impl Fn() -> bool,
    poll: impl Fn(&D) -> Option<&'static str>,
    release: impl Fn((i32, i32)),
) {
    let mut said = false;
    let dev = loop {
        if let Some(d) = open() {
            break d;
        }
        if !said {
            eprintln!("wdpilot: стоп-клавиша ждёт доступа к клавиатуре и мыши; до этого действия отклоняются");
            said = true;
        }
        std::thread::sleep(Duration::from_millis(if cfg!(test) { 5 } else { 500 }));
    };
    let mut n = 0u32;
    loop {
        // Примерно раз в секунду — не отозвано ли разрешение.
        if n % 25 == 0 && !granted() {
            return;
        }
        n = n.wrapping_add(1);
        if let Some(how) = poll(&dev) {
            if stop.raise() {
                eprintln!("wdpilot: ОСТАНОВЛЕНО пользователем ({how})");
                crate::journal::write("kill_switch", None, serde_json::json!({}), Ok(how));
            }
        }
        // ИИ после стопа может больше ничего не вызвать — кнопку мыши отпускаем здесь.
        if stop.stopped() {
            if let Some(at) = stop.take_held_at() {
                release(at);
            }
        }
        stop.beat();
        std::thread::sleep(POLL);
    }
}

pub fn start() -> Arc<Stop> {
    #[cfg(target_os = "macos")]
    crate::mac::no_nap();
    let stop = Arc::new(Stop::new());
    let s = stop.clone();
    std::thread::spawn(move || loop {
        watch(&s, open_device, still_granted, |ds: &DeviceState| {
            let (x, y) = ds.get_mouse().coords;
            if corner(x, y) {
                Some("corner")
            } else if hotkey(&ds.get_keys()) {
                Some("hotkey")
            } else {
                None
            }
        }, crate::platform::release_left);
    });
    stop
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    #[test]
    fn hotkey_on_every_os() {
        use Keycode::*;
        assert!(hotkey(&[LControl, LAlt, Q]));
        assert!(hotkey(&[RControl, RAlt, Q]));
        // так Option приходит на macOS
        assert!(hotkey(&[LControl, LOption, Q]));
        assert!(hotkey(&[RControl, ROption, Q]));
        assert!(!hotkey(&[LControl, Q]));
        assert!(!hotkey(&[LOption, Q]));
        assert!(!hotkey(&[LControl, Command, Q]));
    }

    #[test]
    fn corner_only() {
        assert!(corner(0, 0) && corner(3, 3) && corner(-3, 2));
        assert!(!corner(4, 0) && !corner(0, 500));
    }

    #[test]
    fn no_beat_means_refusal() {
        let s = Stop::new();
        assert_eq!(s.check(), Err(NOT_ALIVE.to_string()));
        s.beat();
        assert_eq!(s.check(), Ok(()));
        s.raise();
        assert_eq!(s.check(), Err(STOPPED.to_string()));
        s.reset();
        assert_eq!(s.check(), Ok(()));
        std::thread::sleep(MAX_SILENCE + Duration::from_millis(150));
        assert_eq!(s.check(), Err(NOT_ALIVE.to_string()), "замолчавший поток стопа");
        assert!(s.sleep(5.0).is_err(), "ожидание не продолжается без стопа");
    }

    /// Разрешение дали уже после запуска: стоп обязан заработать, а не пропасть до перезапуска.
    #[test]
    fn thread_waits_for_permission() {
        let s = Arc::new(Stop::new());
        let (t, asked) = (s.clone(), Arc::new(AtomicU32::new(0)));
        let a = asked.clone();
        std::thread::spawn(move || {
            watch(&t, || (a.fetch_add(1, Ordering::SeqCst) >= 3).then_some(()), || true, |_| None, |_| ())
        });
        assert_eq!(s.check_start(), Ok(()));
        assert!(asked.load(Ordering::SeqCst) >= 4);
    }

    /// Разрешение отозвали: поток перестаёт ставить отметки, действия отклоняются.
    #[test]
    fn revoked_permission_stops_actions() {
        let s = Stop::new();
        watch(&s, || Some(()), || false, |_| None, |_| ());
        assert_eq!(s.check(), Err(NOT_ALIVE.to_string()));
    }

    /// Стоп при удерживаемой кнопке мыши: её отпускает поток стопа, ровно один раз.
    #[test]
    fn stop_releases_mouse_button() {
        let (s, n, polls) = (Stop::new(), AtomicU32::new(0), AtomicU32::new(0));
        let at = std::sync::Mutex::new(None);
        s.set_held_at(-1440, 300);
        watch(&s, || Some(()), || polls.load(Ordering::SeqCst) < 25, |_| {
            polls.fetch_add(1, Ordering::SeqCst);
            Some("hotkey")
        }, |p| {
            n.fetch_add(1, Ordering::SeqCst);
            *at.lock().unwrap() = Some(p);
        });
        assert!(s.stopped());
        assert_eq!(n.load(Ordering::SeqCst), 1);
        assert_eq!(*at.lock().unwrap(), Some((-1440, 300)), "отпущена в точке нажатия, а не под курсором");
    }

    #[test]
    fn held_point_survives_negative_coords() {
        for (x, y) in [(0, 0), (-1440, 300), (2559, -900), (i32::MIN, i32::MAX)] {
            assert_eq!(unpack(pack(x, y)), (x, y));
        }
        let s = Stop::new();
        assert_eq!(s.take_held_at(), None);
        s.set_held_at(5, 7);
        assert_eq!(s.take_held_at(), Some((5, 7)));
        assert_eq!(s.take_held_at(), None, "отпускает только один поток");
    }

    /// Сигнал завершения: всё отклоняется, и новое «Да» (reset) этого не отменяет.
    #[test]
    fn terminate_cannot_be_undone() {
        let s = Stop::new();
        s.beat();
        s.terminate();
        assert!(s.stopped() && s.quitting());
        s.reset();
        assert_eq!(s.check(), Err(QUITTING.to_string()));
        assert!(s.sleep(5.0).is_err(), "долгое удержание клавиши прерывается сразу");
    }
}
