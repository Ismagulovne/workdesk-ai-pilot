//! WorkDesk AI Pilot (wdpilot) — MCP-сервер (stdio, JSON-RPC 2.0).
//! Даёт ИИ-агенту (Claude Code, Claude Desktop или своему агенту на Claude API)
//! видеть ОДНО выбранное пользователем окно и управлять в нём мышью и клавиатурой.
//!
//! Автор и правообладатель: Нурболат Исмагулов.

mod config;
mod journal;
mod keys;
mod killswitch;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
mod mac_shot;
mod pilot;
mod platform;
mod ocr;
mod policy;
mod tools;

use serde_json::{json, Value};
use std::io::{self, BufRead, Write};

const PROTOCOL_FALLBACK: &str = "2025-06-18";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("wdpilot {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{HELP}\n\nОстановить ИИ в любой момент: {} или увести мышь в левый верхний угол экрана.\n\
                  Настройки: config.json в папке настроек WorkDeskPilot; журнал действий — в папке logs.", killswitch::KEYS);
        return;
    }
    if args.iter().any(|a| a == "--self-test") {
        // Проверка в CI: протокол MCP и описание инструментов без доступа к экрану.
        std::process::exit(tools::self_test());
    }

    platform::init();
    let cfg = config::Config::load();
    if args.iter().any(|a| a == "--list-windows") {
        // Отладка без MCP: какие окна видит wdpilot.
        #[cfg(target_os = "macos")]
        if let Err(e) = mac::need_screen(mac::screen_granted()) {
            eprintln!("wdpilot: {e}");
            std::process::exit(1);
        }
        match pilot::windows_json(&cfg) {
            Ok(v) => println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default()),
            Err(e) => {
                eprintln!("wdpilot: {e}");
                std::process::exit(1);
            }
        }
        return;
    }
    // Список запретов пользователя: правит только человек (у ИИ такого инструмента нет).
    let flag_value = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
    if args.iter().any(|a| a == "--blocklist" || a == "--block" || a == "--unblock") {
        let mut cfg = cfg;
        if let Some(v) = flag_value("--block") {
            let v = v.trim().to_string();
            if !v.is_empty() && !cfg.blocked_targets.iter().any(|b| b.to_lowercase() == v.to_lowercase()) {
                cfg.blocked_targets.push(v);
            }
        }
        if let Some(v) = flag_value("--unblock") {
            let v = v.trim().to_lowercase();
            cfg.blocked_targets.retain(|b| b.to_lowercase() != v);
        }
        if args.iter().any(|a| a == "--block" || a == "--unblock") {
            if let Err(e) = cfg.save() {
                eprintln!("wdpilot: не удалось сохранить config.json: {e}");
                std::process::exit(1);
            }
        }
        println!("Список запретов ({}):", cfg.blocked_targets.len());
        for b in &cfg.blocked_targets {
            println!("  {b}");
        }
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--ocr") {
        // Диагностика защиты: что распознано в окне и найдена ли запретная фраза.
        let id: u32 = args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(0);
        let code = match pilot::ocr_window(id, &cfg) {
            Ok(report) => {
                println!("{report}");
                0
            }
            Err(e) => {
                eprintln!("wdpilot: {e}");
                1
            }
        };
        std::process::exit(code);
    }

    let stop = killswitch::start();
    #[cfg(unix)]
    on_quit_signals(stop.clone());
    let mut pilot = pilot::Pilot::new(cfg, stop);

    let stdin = io::stdin();
    let mut out = io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                send(&mut out, json!({"jsonrpc": "2.0", "id": null,
                    "error": {"code": -32700, "message": format!("parse error: {e}")}}));
                continue;
            }
        };
        if let Some(resp) = handle(Some(&mut pilot), &msg) {
            send(&mut out, resp);
        }
    }
}

/// SIGTERM, SIGHUP, SIGINT (клиент MCP закрылся, система выключается): остановить всё, как стоп-клавишей.
/// Основной поток на ближайшей проверке (до 50 мс) прерывает действие и отпускает клавиши
/// и модификаторы, поток стопа отпускает кнопку мыши; затем выход.
/// От SIGKILL защиты нет: процесс исчезает сразу, и отпустить зажатое некому.
#[cfg(unix)]
fn on_quit_signals(stop: std::sync::Arc<killswitch::Stop>) {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
    let Ok(mut sigs) = signal_hook::iterator::Signals::new([SIGTERM, SIGHUP, SIGINT]) else {
        eprintln!("wdpilot: не удалось подписаться на сигналы завершения");
        return;
    };
    std::thread::spawn(move || {
        if let Some(sig) = sigs.forever().next() {
            stop.terminate();
            eprintln!("wdpilot: сигнал {sig}, управление остановлено");
            std::thread::sleep(std::time::Duration::from_millis(600));
            if let Some(at) = stop.take_held_at() {
                platform::release_left(at);
            }
            std::process::exit(128 + sig);
        }
    });
}

fn send(out: &mut impl Write, v: Value) {
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

/// Обработка одного сообщения JSON-RPC. `pilot = None` — режим самопроверки без экрана.
pub fn handle(pilot: Option<&mut pilot::Pilot>, msg: &Value) -> Option<Value> {
    let id = msg.get("id")?.clone(); // без id — уведомление, ответ не нужен
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));
    let result: Result<Value, (i64, String)> = match method {
        "initialize" => Ok(json!({
            "protocolVersion": params.get("protocolVersion").and_then(Value::as_str).unwrap_or(PROTOCOL_FALLBACK),
            "capabilities": { "tools": { "listChanged": false } },
            "serverInfo": { "name": "wdpilot", "version": env!("CARGO_PKG_VERSION") },
            "instructions": tools::INSTRUCTIONS,
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools::list() })),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            match pilot {
                Some(p) => Ok(tools::call(p, name, &args)),
                None => Ok(tools::error_result("самопроверка: экран недоступен")),
            }
        }
        _ => Err((-32601, format!("method not found: {method}"))),
    };
    Some(match result {
        Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
        Err((code, message)) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}),
    })
}

const HELP: &str = "wdpilot — WorkDesk AI Pilot, MCP-сервер управления одним окном.

Запуск как MCP-сервер (stdio):   wdpilot
Список окон (отладка):           wdpilot --list-windows
Список запретов:                 wdpilot --blocklist
Добавить в запреты:              wdpilot --block «ТОО ФРК РОЗНИЦА»
Убрать из запретов:              wdpilot --unblock «ТОО ФРК РОЗНИЦА»
Проверка без экрана (CI):        wdpilot --self-test
Версия:                          wdpilot --version";
