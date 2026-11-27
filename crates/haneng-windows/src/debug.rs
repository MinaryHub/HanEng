//! 진단 로그 — 기본 꺼짐. 배지가 뜨거나 숨는 **이유**를 파일에 남긴다.
//!
//! 데몬은 콘솔 없는 GUI 앱(`windows_subsystem = "windows"`)이고 로그인 시
//! 자동 실행되므로, stderr 대신 파일에 쓴다. 켜는 방법 두 가지:
//! - `config.txt`에 `debug_log = on` (자동 실행되는 데몬용 — 재시작 필요)
//! - 환경변수 `HANENG_DEBUG=1` (직접 실행할 때)
//!
//! **입력 내용은 절대 기록하지 않는다** — 컨트롤 종류·좌표·판정 결과만 남긴다.
//! (요소 이름은 사용자가 입력한 글자일 수 있어 기록하지 않는다.)

use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;

/// 로그 파일 상한 — 넘으면 지우고 새로 쓴다(상주 데몬이라 무한정 커지면 안 된다).
const MAX_BYTES: u64 = 1_000_000;

pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("HANENG_DEBUG").is_some()
            || haneng_core::config::load_config().extra("debug_log") == Some("on")
    })
}

fn log_path() -> Option<PathBuf> {
    haneng_core::config::config_dir().map(|dir| dir.join("debug.log"))
}

/// 이번 폴링 틱에 쌓인 줄들.
static CURRENT: Mutex<String> = Mutex::new(String::new());
/// 직전에 파일에 쓴 틱의 내용 — 같으면 건너뛴다.
static LAST: Mutex<String> = Mutex::new(String::new());

/// 진단 한 줄을 이번 틱 버퍼에 쌓는다. 실제 기록은 [`end_tick`]에서.
pub fn log(msg: &str) {
    if !enabled() {
        return;
    }
    if let Ok(mut cur) = CURRENT.lock() {
        cur.push_str(msg);
        cur.push('\n');
    }
}

/// 폴링 틱 하나를 마감한다: 이번 틱의 줄 묶음이 **직전 틱과 같으면 건너뛴다.**
///
/// 줄 단위로 직전 줄과 비교하면, 한 틱에 여러 줄을 남기는 경로(UIA 폴백:
/// "win32 카렛 없음" → "UIA: …" → "표시(UIA 폴백)…")에서 줄이 번갈아 나와
/// 중복 제거가 전혀 안 된다 — 초당 20줄 가까이 쌓여 금세 1MB 상한에 닿는다.
/// 그래서 틱 전체를 한 단위로 비교한다.
pub fn end_tick() {
    if !enabled() {
        return;
    }
    let tick = match CURRENT.lock() {
        Ok(mut cur) => std::mem::take(&mut *cur),
        Err(_) => return,
    };
    if tick.is_empty() {
        return;
    }
    let Ok(mut last) = LAST.lock() else { return };
    if *last == tick {
        return;
    }
    write_lines(&tick);
    *last = tick;
}

fn write_lines(lines: &str) {
    let Some(path) = log_path() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > MAX_BYTES {
        let _ = std::fs::remove_file(&path);
    }
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    else {
        return;
    };
    let t: SYSTEMTIME = unsafe {
        let mut t = std::mem::zeroed();
        GetLocalTime(&mut t);
        t
    };
    let stamp = format!(
        "{:02}:{:02}:{:02}.{:03}",
        t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    );
    let mut out = String::with_capacity(lines.len() + 16 * 4);
    for line in lines.lines() {
        out.push_str(&stamp);
        out.push(' ');
        out.push_str(line);
        out.push('\n');
    }
    let _ = file.write_all(out.as_bytes());
}
