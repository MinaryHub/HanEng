//! 한글 IME 상태 질의.
//!
//! 포커스 컨트롤의 기본 IME 윈도우에 WM_IME_CONTROL/IMC_GETOPENSTATUS를
//! 보내 한글 모드 여부를 읽는다. 한글 IME가 없는 환경에서는 None.

use std::mem::{size_of, zeroed};
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::UI::Input::Ime::ImmGetDefaultIMEWnd;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetCaretBlinkTime, GetClassNameW, GetClientRect, GetForegroundWindow, GetGUIThreadInfo,
    GetWindowLongW, GetWindowThreadProcessId, SendMessageTimeoutW, ES_READONLY, GUITHREADINFO,
    GUI_CARETBLINKING, GWL_STYLE, SMTO_ABORTIFHUNG, WM_IME_CONTROL,
};

/// IME 열림 상태(한글 IME에서 = 한글 모드 여부).
const IMC_GETOPENSTATUS: usize = 0x0005;

/// Scintilla Win32 메시지 상수 (Scintilla.h).
const SCI_GETCURRENTPOS: u32 = 2008;
const SCI_GETREADONLY: u32 = 2140;
const SCI_POINTXFROMPOSITION: u32 = 2164;
const SCI_POINTYFROMPOSITION: u32 = 2165;
const SCI_LINEFROMPOSITION: u32 = 2166;
const SCI_TEXTHEIGHT: u32 = 2279;
const SCI_GETFOCUS: u32 = 2381;

/// SendMessageW 대신 타임아웃 버전을 쓴다: 대상 프로세스가 멈춰 있으면
/// 배지 갱신(메시지 루프)까지 함께 멈추기 때문.
unsafe fn send_timeout(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> Option<usize> {
    let mut result: usize = 0;
    let ok = SendMessageTimeoutW(hwnd, msg, wparam, lparam, SMTO_ABORTIFHUNG, 50, &mut result);
    if ok == 0 {
        None
    } else {
        Some(result)
    }
}

/// 창의 클래스 이름(입력 내용과 무관 — 진단 로그 및 컨트롤 판별용).
unsafe fn window_class_name(hwnd: HWND) -> String {
    if hwnd.is_null() {
        return String::new();
    }
    let mut buf = [0u16; 128];
    let len = GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

/// 포그라운드 창 스레드의 GUI 상태 정보.
unsafe fn foreground_gui_info() -> Option<GUITHREADINFO> {
    let foreground = GetForegroundWindow();
    if foreground.is_null() {
        return None;
    }
    let thread = GetWindowThreadProcessId(foreground, std::ptr::null_mut());
    let mut info: GUITHREADINFO = zeroed();
    info.cbSize = size_of::<GUITHREADINFO>() as u32;
    if GetGUIThreadInfo(thread, &mut info) == 0 {
        None
    } else {
        Some(info)
    }
}

/// 포커스 컨트롤의 IME 열림 상태를 질의한다. `None` = 응답 없음
/// (IME 창이 없거나 타임아웃) — 호출자는 마지막으로 알아낸 값으로 폴백한다.
pub fn query_korean_mode() -> Option<bool> {
    unsafe {
        let foreground = GetForegroundWindow();
        if foreground.is_null() {
            return None;
        }
        // 포커스 컨트롤 기준이 창 기준보다 정확하다 (스레드가 같으면 동일).
        let thread = GetWindowThreadProcessId(foreground, std::ptr::null_mut());
        let mut info: GUITHREADINFO = zeroed();
        info.cbSize = size_of::<GUITHREADINFO>() as u32;
        let target = if GetGUIThreadInfo(thread, &mut info) != 0 && !info.hwndFocus.is_null() {
            info.hwndFocus
        } else {
            foreground
        };
        let ime = ImmGetDefaultIMEWnd(target);
        if ime.is_null() {
            if crate::debug::enabled() {
                crate::debug::log("IME 질의 실패(기본 IME 창 없음)");
            }
            return None;
        }
        let Some(result) = send_timeout(ime, WM_IME_CONTROL, IMC_GETOPENSTATUS, 0) else {
            if crate::debug::enabled() {
                crate::debug::log("IME 질의 실패(타임아웃/권한 차단)");
            }
            return None;
        };
        Some(result != 0)
    }
}

enum ScintillaCaret {
    NotScintilla,
    Hide,
    Unavailable,
    Show((i32, i32, i32)),
}

/// Scintilla(SciTE, Notepad++ 등) 컨트롤에 직접 카렛 좌표를 질의한다.
/// DirectWrite(`technology=1`) 모드에서는 Scintilla가 `ShowCaret()`을 생략하고
/// UI Automation(`TextPattern`)도 구현하지 않으므로 이 경로가 가장 정확하다.
/// 메시지 전송이 실패하면(예: 관리자 권한 차이로 UIPI 차단) `Unavailable`을
/// 돌려줘 기존 Win32 카렛 경로로 폴백하게 한다.
unsafe fn caret_via_scintilla(hwnd_focus: HWND) -> ScintillaCaret {
    if hwnd_focus.is_null() {
        return ScintillaCaret::NotScintilla;
    }
    let class = window_class_name(hwnd_focus);
    if !crate::caret_state::is_scintilla_class(&class) {
        return ScintillaCaret::NotScintilla;
    }
    reset_caret_blink();
    if IsWindowEnabled(hwnd_focus) == 0 {
        crate::debug::log("Scintilla: 비활성 컨트롤 → 표시 안 함");
        return ScintillaCaret::Hide;
    }
    let Some(focus) = send_timeout(hwnd_focus, SCI_GETFOCUS, 0, 0) else {
        crate::debug::log("Scintilla: SCI_GETFOCUS 응답 없음(타임아웃/UIPI) → win32 폴백");
        return ScintillaCaret::Unavailable;
    };
    if focus == 0 {
        crate::debug::log("Scintilla: 포커스 없음(SCI_GETFOCUS=0) → 표시 안 함");
        return ScintillaCaret::Hide;
    }
    if let Some(readonly) = send_timeout(hwnd_focus, SCI_GETREADONLY, 0, 0) {
        if readonly != 0 {
            crate::debug::log("Scintilla: 읽기 전용 문서 → 표시 안 함");
            return ScintillaCaret::Hide;
        }
    }
    let Some(pos) = send_timeout(hwnd_focus, SCI_GETCURRENTPOS, 0, 0) else {
        crate::debug::log("Scintilla: SCI_GETCURRENTPOS 응답 없음 → win32 폴백");
        return ScintillaCaret::Unavailable;
    };
    let Some(x) = send_timeout(hwnd_focus, SCI_POINTXFROMPOSITION, 0, pos as isize) else {
        crate::debug::log("Scintilla: SCI_POINTXFROMPOSITION 응답 없음 → win32 폴백");
        return ScintillaCaret::Unavailable;
    };
    let Some(y) = send_timeout(hwnd_focus, SCI_POINTYFROMPOSITION, 0, pos as isize) else {
        crate::debug::log("Scintilla: SCI_POINTYFROMPOSITION 응답 없음 → win32 폴백");
        return ScintillaCaret::Unavailable;
    };
    let Some(line) = send_timeout(hwnd_focus, SCI_LINEFROMPOSITION, pos, 0) else {
        crate::debug::log("Scintilla: SCI_LINEFROMPOSITION 응답 없음 → win32 폴백");
        return ScintillaCaret::Unavailable;
    };
    let Some(height) = send_timeout(hwnd_focus, SCI_TEXTHEIGHT, line, 0) else {
        crate::debug::log("Scintilla: SCI_TEXTHEIGHT 응답 없음 → win32 폴백");
        return ScintillaCaret::Unavailable;
    };
    let cx = x as isize as i32;
    let cy = y as isize as i32;
    let h = (height as isize as i32).max(1);
    let mut client: RECT = zeroed();
    if GetClientRect(hwnd_focus, &mut client) != 0
        && (cx < client.left || cx > client.right || cy + h <= client.top || cy >= client.bottom)
    {
        crate::debug::log("Scintilla: 카렛이 뷰포트 밖 → 표시 안 함");
        return ScintillaCaret::Hide;
    }
    let mut top_left = POINT { x: cx, y: cy };
    let mut bottom = POINT { x: cx, y: cy + h };
    if ClientToScreen(hwnd_focus, &mut top_left) == 0
        || ClientToScreen(hwnd_focus, &mut bottom) == 0
    {
        return ScintillaCaret::Unavailable;
    }
    ScintillaCaret::Show((top_left.x, top_left.y, bottom.y))
}

/// 포커스 창의 텍스트 카렛(입력 커서) 위치를 화면 좌표 `(left, top, bottom)`로
/// 돌려준다. `None` = 유효한 카렛 없음(배지를 숨기는 근거).
///
/// 1) 포커스 창이 Scintilla(SciTE 등)면 Scintilla 메시지로 직접 조회한다.
/// 2) 표준 Win32 카렛(`GUITHREADINFO.rcCaret`)을 읽고 —
///    메모장·Win32/WinForms 대화상자 등에서 가장 빠르고 정확하다.
/// 3) 그게 없으면(크롬·Electron·일부 UWP는 자체 카렛을 그려 `hwndCaret`이
///    비어 있다) UI Automation TextPattern의 선택 영역 사각형으로 폴백한다.
pub fn caret_screen_rect() -> Option<(i32, i32, i32)> {
    // 진단 문자열은 로그가 켜져 있을 때만 만든다(폴링마다 할당하지 않게).
    let debug = crate::debug::enabled();
    match unsafe { foreground_gui_info() } {
        Some(info) => {
            match unsafe { caret_via_scintilla(info.hwndFocus) } {
                ScintillaCaret::Show(rect) => {
                    if debug {
                        crate::debug::log(&format!(
                            "표시(Scintilla): x={} top={} bottom={}",
                            rect.0, rect.1, rect.2
                        ));
                    }
                    return Some(rect);
                }
                ScintillaCaret::Hide => return None,
                ScintillaCaret::NotScintilla | ScintillaCaret::Unavailable => {}
            }
            if let Some(rect) = caret_via_win32(&info) {
                if debug {
                    crate::debug::log(&format!(
                        "표시(win32 카렛): x={} top={} bottom={}",
                        rect.0, rect.1, rect.2
                    ));
                }
                return Some(rect);
            }
        }
        None => {
            reset_caret_blink();
            crate::debug::log("win32 카렛 없음(GUI 정보 없음) → UIA 폴백 시도");
        }
    }
    let rect = unsafe { caret_via_uia() };
    if debug {
        match rect {
            Some(r) => crate::debug::log(&format!(
                "표시(UIA 폴백): x={} top={} bottom={}",
                r.0, r.1, r.2
            )),
            None => crate::debug::log("숨김: 카렛을 못 읽음(win32·UIA 모두)"),
        }
    }
    rect
}

/// 표준 Win32 카렛(`GUITHREADINFO.rcCaret`) → 화면 좌표.
fn caret_via_win32(info: &GUITHREADINFO) -> Option<(i32, i32, i32)> {
    unsafe {
        if info.hwndCaret.is_null() {
            reset_caret_blink();
            if crate::debug::enabled() {
                let class = window_class_name(info.hwndFocus);
                crate::debug::log(&format!(
                    "win32 카렛 없음(hwndCaret=null, focus_class={class}) → UIA 폴백 시도"
                ));
            }
            return None;
        }
        let r = info.rcCaret;
        // 편집이 끝나도 카렛이 남아 있는 앱(파워포인트 글상자 바깥 클릭 등)에서
        // 배지가 붙박이가 되는 것을 막는다 — caret_state.rs 참고.
        let blinking = info.flags & GUI_CARETBLINKING != 0;
        if !caret_alive(
            info.hwndCaret as usize,
            blinking,
            (r.left, r.top, r.right, r.bottom),
        ) {
            if crate::debug::enabled() {
                let class = window_class_name(info.hwndCaret);
                crate::debug::log(&format!(
                    "win32 카렛이 숨겨짐(깜박임 멈춤, class={class}) → 표시 안 함"
                ));
            }
            return None;
        }
        // 입력 불가한 컨트롤엔 표시하지 않는다: 비활성(disabled)이거나, Edit/RichEdit
        // 컨트롤에 ES_READONLY가 켜져 있으면 숨긴다. ES_READONLY(0x0800)는 Edit 계열
        // 전용 스타일 비트이므로 다른 클래스에 적용하면 오탐이 날 수 있다.
        if IsWindowEnabled(info.hwndCaret) == 0 {
            if crate::debug::enabled() {
                let class = window_class_name(info.hwndCaret);
                crate::debug::log(&format!(
                    "win32 카렛: 비활성 컨트롤(class={class}) → 표시 안 함"
                ));
            }
            return None;
        }
        let caret_class = window_class_name(info.hwndCaret);
        if crate::caret_state::is_edit_class(&caret_class)
            && GetWindowLongW(info.hwndCaret, GWL_STYLE) & ES_READONLY != 0
        {
            if crate::debug::enabled() {
                crate::debug::log(&format!(
                    "win32 카렛: 읽기 전용 컨트롤(class={caret_class}) → 표시 안 함"
                ));
            }
            return None;
        }
        // 높이 0이면 실제 카렛이 아니다 (질의 실패·스텁 값).
        if r.bottom <= r.top {
            if crate::debug::enabled() {
                crate::debug::log(&format!(
                    "win32 카렛: 높이 0(유효하지 않은 rcCaret, class={caret_class}) → 표시 안 함"
                ));
            }
            return None;
        }
        // rcCaret은 hwndCaret 클라이언트 좌표 → 화면 좌표로 변환.
        let mut top_left = POINT {
            x: r.left,
            y: r.top,
        };
        let mut bottom = POINT {
            x: r.left,
            y: r.bottom,
        };
        if ClientToScreen(info.hwndCaret, &mut top_left) == 0
            || ClientToScreen(info.hwndCaret, &mut bottom) == 0
        {
            return None;
        }
        Some((top_left.x, top_left.y, bottom.y))
    }
}

thread_local! {
    /// 폴링 타이머 스레드 전용 — 카렛 깜박임 관찰 상태.
    static CARET_BLINK: RefCell<crate::caret_state::CaretBlink> = const {
        RefCell::new(crate::caret_state::CaretBlink::new())
    };
}

/// 깜박임이 꺼진 것을 "카렛이 사라졌다"로 보기까지의 유예 —
/// 깜박임 주기의 2배 + 여유(꺼짐 구간을 사라짐으로 오판하지 않게).
fn blink_grace() -> std::time::Duration {
    // 0 또는 INFINITE = "깜박이지 않음" 설정 → 켜짐 상태가 유지되므로 짧게.
    let ms = unsafe { GetCaretBlinkTime() };
    if ms == 0 || ms == u32::MAX {
        std::time::Duration::from_millis(300)
    } else {
        std::time::Duration::from_millis((ms as u64 * 2 + 250).min(2500))
    }
}

/// 포그라운드/카렛 창을 떠났을 때 관찰 상태를 초기화한다.
fn reset_caret_blink() {
    CARET_BLINK.with(|cell| cell.borrow_mut().reset());
}

/// 카렛이 지금도 살아 있는가(= 배지를 계속 띄워도 되는가).
fn caret_alive(hwnd: usize, blinking: bool, rect: (i32, i32, i32, i32)) -> bool {
    let grace = blink_grace();
    let now = std::time::Instant::now();
    CARET_BLINK.with(|cell| cell.borrow_mut().update(hwnd, blinking, rect, now, grace))
}

use std::cell::RefCell;
use windows::core::Interface;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, SAFEARRAY,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetLBound, SafeArrayGetUBound,
    SafeArrayUnaccessData,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationCacheRequest,
    IUIAutomationTextPattern, IUIAutomationTextRange, IUIAutomationValuePattern,
    TextUnit_Character, UIA_AutomationIdPropertyId, UIA_ControlTypePropertyId,
    UIA_DocumentControlTypeId, UIA_EditControlTypeId, UIA_HasKeyboardFocusPropertyId,
    UIA_IsEnabledPropertyId, UIA_ProcessIdPropertyId, UIA_TextPatternId,
    UIA_ValueIsReadOnlyPropertyId, UIA_ValuePatternId,
};

/// UIA 크로스 프로세스 호출의 상한. 기본값(연결 2초·트랜잭션 20초)이면 응답
/// 없는 앱 하나가 폴링 스레드 — 배지·트레이 메뉴가 도는 메시지 루프 — 를
/// 최대 20초 멈춘다. 넘기면 그 틱은 실패(배지 숨김)로 끝나고 다음 틱에 재시도.
const UIA_CONNECTION_TIMEOUT_MS: u32 = 1000;
const UIA_TRANSACTION_TIMEOUT_MS: u32 = 500;

/// UIA 클라이언트와, 판정에 필요한 속성·패턴을 **한 번의 왕복으로** 받아오는
/// 캐시 요청. 속성마다 `Current*`로 물으면 틱마다 크로스 프로세스 호출이
/// 8~9번 오가지만, 캐시 요청으로 포커스 요소를 받으면 1번이면 된다.
struct Uia {
    uia: IUIAutomation,
    cache: IUIAutomationCacheRequest,
}

thread_local! {
    /// 폴링 스레드(메시지 루프)에서만 쓰는 UIA 인스턴스 — 최초 1회 생성 후 재사용.
    /// IUIAutomation은 Send/Sync가 아니므로 스레드 로컬에 둔다.
    static UIA: RefCell<Option<Uia>> = const { RefCell::new(None) };
}

unsafe fn create_uia() -> Option<Uia> {
    // 이 스레드는 메시지 루프(STA)다. 이미 초기화돼 있으면 실패를
    // 무시한다 — COM만 살아 있으면 CoCreateInstance는 동작한다.
    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    // 타임아웃 설정(IUIAutomation2)은 CUIAutomation8(Windows 8+)에서만 얻을 수
    // 있다. 없으면 구 클래스로 폴백 — 기본 타임아웃으로 동작은 한다.
    let uia: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
        .or_else(|_| CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER))
        .ok()?;
    if let Ok(uia2) = uia.cast::<IUIAutomation2>() {
        let _ = uia2.SetConnectionTimeout(UIA_CONNECTION_TIMEOUT_MS);
        let _ = uia2.SetTransactionTimeout(UIA_TRANSACTION_TIMEOUT_MS);
    }
    let cache = uia.CreateCacheRequest().ok()?;
    for prop in [
        UIA_ProcessIdPropertyId,
        UIA_HasKeyboardFocusPropertyId,
        UIA_ControlTypePropertyId,
        UIA_IsEnabledPropertyId,
        UIA_AutomationIdPropertyId,
        UIA_ValueIsReadOnlyPropertyId,
    ] {
        cache.AddProperty(prop).ok()?;
    }
    for pattern in [UIA_ValuePatternId, UIA_TextPatternId] {
        cache.AddPattern(pattern).ok()?;
    }
    Some(Uia { uia, cache })
}

/// UI Automation으로 포커스 요소의 캐럿(선택 영역 시작) 사각형을 읽는다.
///
/// Win32 카렛이 없는 앱(크롬 등) 전용 폴백. 텍스트 패턴이 없는 요소(바탕화면
/// 등)에서는 각 단계가 자연스럽게 실패해 `None` → 배지를 숨긴다.
///
/// 주의: 다른 프로세스에 대한 크로스 프로세스 COM 호출이라 대상이 바쁘면
/// 잠깐 지연될 수 있다 — 상한은 `UIA_*_TIMEOUT_MS`. 표준 카렛이 있는 앱은
/// 위 `caret_via_win32`에서 이미 처리되므로, 이 경로는 카렛을 못 읽는
/// 앱에서만 탄다.
unsafe fn caret_via_uia() -> Option<(i32, i32, i32)> {
    UIA.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = Some(create_uia()?);
        }
        let Uia { uia, cache } = slot.as_ref()?;

        // 아래 판정에 쓰는 속성·패턴은 모두 이 한 번의 호출로 캐시된다.
        let element = uia.GetFocusedElementBuildCache(cache).ok()?;
        // GetFocusedElement는 시스템 전역이라, 다른 앱으로 전환해도(예: 크롬에서
        // Alt+Tab) 직전 텍스트 필드를 계속 돌려준다 → 배지가 남는다. Win32 카렛
        // 경로는 포그라운드 기준이라 저절로 숨지만 이 폴백은 그렇지 않으므로,
        // 포커스 요소가 포그라운드 창과 같은 프로세스가 아니면 포커스를 잃은
        // 것으로 보고 숨긴다.
        let foreground = GetForegroundWindow();
        if foreground.is_null() {
            return None;
        }
        let mut fg_pid: u32 = 0;
        GetWindowThreadProcessId(foreground, &mut fg_pid);
        if element.CachedProcessId().ok()? as u32 != fg_pid {
            crate::debug::log("UIA: 포커스 요소가 포그라운드 앱이 아님 → 표시 안 함");
            return None;
        }
        // 아래 판정들의 근거를 한 줄로 남긴다(진단용). 요소 이름은 사용자가 입력한
        // 글자일 수 있어 기록하지 않는다 — 컨트롤 종류·플래그만.
        if crate::debug::enabled() {
            crate::debug::log(&format!(
                "UIA 포커스 요소: ctrl={} focus={:?} enabled={:?} 자동화ID={:?}",
                element.CachedControlType().map(|c| c.0).unwrap_or(-1),
                element.CachedHasKeyboardFocus().map(|b| b.as_bool()),
                element.CachedIsEnabled().map(|b| b.as_bool()),
                element
                    .CachedAutomationId()
                    .map(|s| s.to_string())
                    .unwrap_or_default(),
            ));
        }
        // 같은 앱 안에서 편집을 끝낸 경우(파워포인트에서 글상자 바깥 클릭 등)
        // GetFocusedElement가 캐시된 직전 요소를 계속 돌려줄 수 있다. 요소에
        // 직접 물어 실제로 키보드 포커스가 없으면 숨긴다. 이 속성을 제대로
        // 답하지 않는 요소는 판단 불가로 보고 종전대로 표시한다.
        if !element
            .CachedHasKeyboardFocus()
            .map(|has| has.as_bool())
            .unwrap_or(true)
        {
            return None;
        }
        // 편집 가능한 텍스트 필드에서만 배지를 띄운다. 편집 컨트롤(Edit)이나
        // 리치 편집기(Document)만 허용 — 일반 웹 페이지의 단순 텍스트 선택에서
        // 배지가 뜨는 오탐을 줄인다.
        let ctype = element.CachedControlType().ok()?;
        if ctype != UIA_EditControlTypeId && ctype != UIA_DocumentControlTypeId {
            crate::debug::log("UIA: 편집/문서 컨트롤이 아님 → 표시 안 함");
            return None;
        }
        // 입력 불가한 필드엔 표시하지 않는다: 비활성(disabled)이거나, ValuePattern이
        // 읽기 전용을 보고하면 숨긴다. 클릭이 편집 불가 영역으로 옮겨가면(예: 웹
        // 페이지의 읽기 전용 본문) 여기서 걸러진다. ValuePattern 미지원 요소(일부
        // 리치 편집기)는 편집 가능으로 간주해 통과시킨다.
        if !element.CachedIsEnabled().ok()?.as_bool() {
            return None;
        }
        if let Ok(value) =
            element.GetCachedPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
        {
            if value
                .CachedIsReadOnly()
                .map(|b| b.as_bool())
                .unwrap_or(false)
            {
                return None;
            }
        }
        // 텍스트 패턴 미지원이면 캐시된 패턴이 널 → from_abi가 Err 처리.
        let pattern: IUIAutomationTextPattern =
            element.GetCachedPatternAs(UIA_TextPatternId).ok()?;
        // 선택 영역·사각형은 캐시할 수 없는 메서드 호출이라 여기서부터는 실시간.
        let selection = pattern.GetSelection().ok()?;
        if selection.Length().ok()? < 1 {
            crate::debug::log("UIA: 선택 영역 없음 → 표시 안 함");
            return None;
        }
        let range = selection.GetElement(0).ok()?;

        // 접힌 캐럿(선택 없음)은 사각형이 빌 수 있다 → 한 글자만큼 넓혀 재시도.
        if let Some(rect) = first_rect(&range) {
            crate::debug::log("UIA: 선택 영역 사각형 사용");
            return Some(rect);
        }
        range.ExpandToEnclosingUnit(TextUnit_Character).ok()?;
        crate::debug::log("UIA: 빈 선택 → 한 글자 확장 사각형 사용");
        first_rect(&range)
    })
}

/// 텍스트 범위의 첫 경계 사각형을 화면 좌표 `(left, top, bottom)`로.
/// GetBoundingRectangles는 [left, top, width, height, ...] double SAFEARRAY.
unsafe fn first_rect(range: &IUIAutomationTextRange) -> Option<(i32, i32, i32)> {
    let sa = range.GetBoundingRectangles().ok()?;
    if sa.is_null() {
        return None;
    }
    let rect = read_first_rect(sa);
    let _ = SafeArrayDestroy(sa);
    rect
}

unsafe fn read_first_rect(sa: *const SAFEARRAY) -> Option<(i32, i32, i32)> {
    let lbound = SafeArrayGetLBound(sa, 1).ok()?;
    let ubound = SafeArrayGetUBound(sa, 1).ok()?;
    if ubound - lbound + 1 < 4 {
        return None; // 사각형 하나도 없음.
    }
    let mut data: *mut std::ffi::c_void = std::ptr::null_mut();
    SafeArrayAccessData(sa, &mut data).ok()?;
    let f = data as *const f64;
    let left = *f;
    let top = *f.add(1);
    let height = *f.add(3);
    let _ = SafeArrayUnaccessData(sa);
    let l = left.round() as i32;
    let t = top.round() as i32;
    let b = (top + height).round() as i32;
    // 높이가 0/음수면 최소 1px로 — 호출자는 top<bottom을 기대한다.
    Some((l, t, if b > t { b } else { t + 1 }))
}
