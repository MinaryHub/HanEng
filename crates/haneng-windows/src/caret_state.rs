//! 플랫폼 독립 카렛 깜박임 상태 머신 및 컨트롤 클래스 판별.
//!
//! Windows API에 의존하지 않으므로 Linux/macOS 개발 머신에서도 단위 테스트할 수 있다.

use std::time::{Duration, Instant};

/// 카렛이 아직 살아 있는지 판단하려고 깜박임을 관찰한 상태.
pub struct CaretBlink {
    /// 관찰 중인 `hwndCaret`.
    hwnd: usize,
    /// 마지막으로 "깜박임 켜짐"을 본 시각. `None`이면 이 창에서 깜박임을
    /// 한 번도 못 본 것 — 판단 근거가 없다는 뜻이다.
    last_on: Option<Instant>,
    /// 마지막으로 관찰한 `rcCaret` `(left, top, right, bottom)`.
    /// 깜박임이 멈춘 뒤에도 카렛이 이동·리사이즈되면(예: SciTE가 `technology=0`
    /// 에서 `technology=1`로 전환된 뒤 `ShowCaret`을 더 이상 부르지 않는 경우)
    /// 살아 있는 것으로 회복한다.
    last_rect: (i32, i32, i32, i32),
}

impl CaretBlink {
    pub const fn new() -> Self {
        Self {
            hwnd: 0,
            last_on: None,
            last_rect: (0, 0, 0, 0),
        }
    }

    /// 포그라운드 창이 없거나 `hwndCaret`이 비어 있을 때 호출해 이전 창의
    /// 만료된 깜박임 기록이 남지 않도록 초기화한다.
    pub fn reset(&mut self) {
        self.hwnd = 0;
        self.last_on = None;
        self.last_rect = (0, 0, 0, 0);
    }

    /// 이번 틱의 카렛 상태를 반영하고, 카렛이 살아 있다고 볼지 반환한다.
    pub fn update(
        &mut self,
        hwnd: usize,
        blinking: bool,
        rect: (i32, i32, i32, i32),
        now: Instant,
        grace: Duration,
    ) -> bool {
        if self.hwnd != hwnd {
            self.hwnd = hwnd;
            self.last_on = None;
            self.last_rect = rect;
        }
        if blinking {
            self.last_on = Some(now);
            self.last_rect = rect;
            return true;
        }
        match self.last_on {
            Some(last) if now.saturating_duration_since(last) < grace => {
                self.last_rect = rect;
                true
            }
            Some(_) => {
                if rect != self.last_rect {
                    // 깜박임은 멈췄지만 위치/크기가 바뀌었다 — 숨겨진 유령 카렛이
                    // 아니라 ShowCaret을 생략하는 모드로 전환된 활성이므로 회복한다.
                    self.last_on = None;
                    self.last_rect = rect;
                    true
                } else {
                    false
                }
            }
            // 깜박인 적 없는 카렛은 판단 불가 → 종전대로 표시.
            None => {
                self.last_rect = rect;
                true
            }
        }
    }
}

/// 표준 Win32 Edit/RichEdit 컨트롤 클래스인가 (`ES_READONLY` 비트 검사 대상).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn is_edit_class(class_name: &str) -> bool {
    class_name.eq_ignore_ascii_case("edit") || class_name.to_ascii_lowercase().contains("richedit")
}

/// Scintilla 편집기 컨트롤 클래스인가 (SciTE, Notepad++ 등).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn is_scintilla_class(class_name: &str) -> bool {
    class_name.eq_ignore_ascii_case("scintilla")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blinking_stays_alive_within_grace() {
        let mut state = CaretBlink::new();
        let t0 = Instant::now();
        let grace = Duration::from_millis(1250);
        let r = (10, 20, 11, 36);

        assert!(state.update(1, true, r, t0, grace));
        assert!(state.update(1, false, r, t0 + Duration::from_millis(500), grace));
        assert!(state.update(1, false, r, t0 + Duration::from_millis(1249), grace));
        assert!(state.update(1, true, r, t0 + Duration::from_millis(1250), grace));
        assert!(state.update(1, false, r, t0 + Duration::from_millis(2000), grace));
    }

    #[test]
    fn frozen_hidden_caret_hides_after_grace() {
        let mut state = CaretBlink::new();
        let t0 = Instant::now();
        let grace = Duration::from_millis(1250);
        let r = (10, 20, 11, 36);

        assert!(state.update(1, true, r, t0, grace));
        assert!(!state.update(1, false, r, t0 + grace, grace));
        // 같은 위치에 계속 멈춰 있으면 계속 숨김 유지.
        assert!(!state.update(1, false, r, t0 + grace + Duration::from_secs(5), grace));
    }

    #[test]
    fn never_blinking_dummy_caret_stays_alive() {
        let mut state = CaretBlink::new();
        let t0 = Instant::now();
        let grace = Duration::from_millis(1250);
        let r = (10, 20, 11, 36);

        assert!(state.update(1, false, r, t0, grace));
        assert!(state.update(1, false, r, t0 + Duration::from_secs(10), grace));
        assert!(state.update(
            1,
            false,
            (30, 20, 31, 36),
            t0 + Duration::from_secs(20),
            grace
        ));
    }

    #[test]
    fn scintilla_mode_transition_recovers_when_rect_changes() {
        let mut state = CaretBlink::new();
        let t0 = Instant::now();
        let grace = Duration::from_millis(1250);
        let r_initial = (10, 20, 11, 36);
        let r_moved = (18, 20, 19, 36);

        // technology=0 구간에서 깜박임 감지.
        assert!(state.update(42, true, r_initial, t0, grace));
        // technology=1 전환 후 유예 경과 → 일단 숨김.
        assert!(!state.update(42, false, r_initial, t0 + grace, grace));
        // 카렛이 이동/리사이즈되면 last_on을 지우고 회복한다.
        assert!(state.update(
            42,
            false,
            r_moved,
            t0 + grace + Duration::from_millis(150),
            grace
        ));
        // 회복 이후에는 가만히 있어도 유지된다.
        assert!(state.update(42, false, r_moved, t0 + Duration::from_secs(10), grace));
    }

    #[test]
    fn reset_clears_expired_state_for_same_hwnd() {
        let mut state = CaretBlink::new();
        let t0 = Instant::now();
        let grace = Duration::from_millis(1250);
        let r = (10, 20, 11, 36);

        assert!(state.update(99, true, r, t0, grace));
        assert!(!state.update(99, false, r, t0 + grace, grace));

        state.reset();
        assert!(state.update(99, false, r, t0 + grace + Duration::from_secs(1), grace));
    }

    #[test]
    fn edit_and_scintilla_class_matching() {
        assert!(is_edit_class("Edit"));
        assert!(is_edit_class("EDIT"));
        assert!(is_edit_class("RichEdit20W"));
        assert!(is_edit_class("RICHEDIT50W"));
        assert!(is_edit_class("msftedit_richedit"));
        assert!(!is_edit_class("Scintilla"));
        assert!(!is_edit_class("Static"));
        assert!(!is_edit_class(""));

        assert!(is_scintilla_class("Scintilla"));
        assert!(is_scintilla_class("SCINTILLA"));
        assert!(is_scintilla_class("scintilla"));
        assert!(!is_scintilla_class("Edit"));
        assert!(!is_scintilla_class("ScintillaView"));
        assert!(!is_scintilla_class(""));
    }
}
