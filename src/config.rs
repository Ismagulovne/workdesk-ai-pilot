//! Настройки: <папка настроек>/WorkDeskPilot/config.json (создаётся при первом запуске).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Приложения, для которых окно выдаётся без диалога согласия: на Windows и Linux - имя программы,
    /// на macOS - com.apple.X с подписью Apple или «идентификатор:TeamID» с подписью этой команды.
    /// По умолчанию пусто: согласие спрашивается всегда.
    pub trusted_apps: Vec<String>,
    /// Приложения, к которым ИИ не допускается никогда (подстрока имени приложения или заголовка).
    pub deny_apps: Vec<String>,
    /// Если заголовок окна содержит одну из подстрок — ввод текста и клавиш запрещён
    /// (окна входа, оплаты, паролей).
    pub secret_title_patterns: Vec<String>,
    /// Ограничения снимка, которые отдаём модели.
    pub max_long_edge: u32,
    pub max_pixels: u32,
    /// Сохранять снимки в журнал (по умолчанию нет — в них могут быть персональные данные).
    pub save_screenshots: bool,
    /// Писать введённый текст в журнал (по умолчанию нет — только длину).
    pub log_typed_text: bool,
    /// Список запретов пользователя (например, боевая база 1С). Видеть цель на экране можно;
    /// клик по ней, по кнопке запуска или Enter, пока она видна, — только с одобрения
    /// пользователя. Заполняет и правит пользователь: `wdpilot --block "…"`, `--unblock "…"`.
    pub blocked_targets: Vec<String>,
    /// config.json есть, но прочитать его не удалось. Пока это так, окна ИИ не выдаются:
    /// иначе список запретов молча оказался бы пустым.
    #[serde(skip)]
    pub broken: Option<String>,
    /// Настройки взяты из файла (а не созданы в тесте) — перечитывать его при работе.
    #[serde(skip)]
    pub from_file: bool,
}

impl Default for Config {
    fn default() -> Self {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        Config {
            trusted_apps: vec![],
            deny_apps: s(&[
                "1password", "bitwarden", "keepass", "lastpass", "dashlane", "enpass",
                "keychain access", "связка ключей", "credential manager", "диспетчер учетных данных",
                "kaspi", "halyk", "homebank", "freedom bank", "jusan", "bcc.kz",
                "wdpilot", "workdesk ai pilot", "claude",
            ]),
            secret_title_patterns: s(&[
                "password", "пароль", "құпия сөз", "passcode", "pin-код", "пин-код",
                "sign in", "log in", "login", "вход в", "войти", "авторизац",
                "2fa", "two-factor", "одноразов", "otp", "cvv", "cvc",
                "payment", "checkout", "оплат", "банковск", "card number", "номер карты",
            ]),
            max_long_edge: 1568,
            max_pixels: 1_150_000,
            save_screenshots: false,
            log_typed_text: false,
            blocked_targets: vec![],
            broken: None,
            from_file: false,
        }
    }
}

pub fn app_dir() -> PathBuf {
    dirs::config_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("WorkDeskPilot")
}

pub fn log_dir() -> PathBuf {
    dirs::data_local_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("WorkDeskPilot")
        .join("logs")
}

impl Config {
    pub fn save(&self) -> Result<(), String> {
        if let Some(e) = &self.broken {
            return Err(e.clone()); // не затирать настройки человека
        }
        std::fs::create_dir_all(app_dir()).map_err(|e| e.to_string())?;
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(app_dir().join("config.json"), text).map_err(|e| e.to_string())
    }

    fn unreadable(e: &str) -> Config {
        let m = format!(
            "Настройки не прочитаны ({e}), поэтому список запретов неизвестен и окна не выдаются. \
             Попросите человека исправить или удалить файл config.json в папке настроек WorkDeskPilot."
        );
        eprintln!("wdpilot: {m}");
        Config { broken: Some(m), ..Config::default() }
    }

    fn parse(bytes: &[u8]) -> Config {
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes); // метка UTF-8 от Блокнота
        serde_json::from_slice(bytes).unwrap_or_else(|e| Config::unreadable(&e.to_string()))
    }

    /// Подхватить запреты, которые человек добавил во время работы (`wdpilot --block`).
    /// Только добавляем: снять запрет можно лишь перезапуском, чтобы этого не сделал ИИ.
    pub fn add_bans(&mut self, fresh: &Config) -> Result<(), String> {
        if let Some(e) = &fresh.broken {
            return Err(e.clone());
        }
        for (old, new) in [
            (&mut self.blocked_targets, &fresh.blocked_targets),
            (&mut self.deny_apps, &fresh.deny_apps),
            (&mut self.secret_title_patterns, &fresh.secret_title_patterns),
        ] {
            for n in new {
                if !old.contains(n) {
                    old.push(n.clone());
                }
            }
        }
        Ok(())
    }

    pub fn load() -> Config {
        let path = app_dir().join("config.json");
        let mut cfg = match std::fs::read(&path) {
            Ok(bytes) => Config::parse(&bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let cfg = Config::default();
                let _ = std::fs::create_dir_all(app_dir());
                if let Ok(text) = serde_json::to_string_pretty(&cfg) {
                    let _ = std::fs::write(&path, text);
                }
                cfg
            }
            Err(e) => Config::unreadable(&e.to_string()),
        };
        cfg.from_file = true;
        // Обязательные запреты нельзя убрать настройками: ИИ не управляет ни самим Pilot,
        // ни чатом Claude (иначе мог бы сам нажать «Разрешить»).
        for m in MANDATORY_DENY {
            if !cfg.deny_apps.iter().any(|d| d.eq_ignore_ascii_case(m)) {
                cfg.deny_apps.push(m.to_string());
            }
        }
        cfg
    }
}

pub const MANDATORY_DENY: [&str; 3] = ["wdpilot", "workdesk ai pilot", "claude"];


#[cfg(test)]
mod tests {
    #[test]
    fn mandatory_in_default() {
        let c = super::Config::default();
        for m in super::MANDATORY_DENY {
            assert!(c.deny_apps.iter().any(|d| d == m));
        }
        assert!(c.blocked_targets.is_empty());
    }

    use super::Config;

    #[test]
    fn damaged_file_does_not_drop_bans() {
        for bad in [&b"{\"blocked_targets\": [\"x\"],}"[..], b"\xFF\xFE{\0}\0"] {
            let c = Config::parse(bad);
            assert!(c.broken.is_some());
            assert!(c.save().is_err(), "файл человека не затирается");
            assert!(Config::default().add_bans(&c).is_err());
        }
        let c = Config::parse(b"\xEF\xBB\xBF{\"blocked_targets\": [\"x\"]}");
        assert!(c.broken.is_none());
        assert_eq!(c.blocked_targets, ["x"]);
    }

    #[test]
    fn bans_added_while_running() {
        let mut run = Config { blocked_targets: vec!["a".into()], ..Config::default() };
        run.add_bans(&Config { blocked_targets: vec!["b".into()], ..Config::default() }).unwrap();
        assert_eq!(run.blocked_targets, ["a", "b"], "новый запрет действует, прежний не снят");
    }
}
