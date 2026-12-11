//! 终端输入矩阵（0.3.5 ③）：断言一次按键经 `on_input` 落到远端的**实际字节**。
//!
//! 0.3.0 起 keydown 与平台文本投递各 `emit` 一次 ⇒ 打一个字符远端收到两个，且中文输入法
//! 首字母在 composition 之前漏出。现在文本只认平台投递（`replace_text_in_range`），keydown
//! 只负责转义序列 / 控制码 / Alt 前缀 / 本地动作。
//!
//! 测试平台的投递口径（官方 gpui 0.3.0 `window.rs:6563-6585`）：`dispatch_keystroke` 先派发
//! KeyDown，随后若该 keystroke 带 `key_char` 且窗口注册了 input handler，就再走一次
//! `dispatch_input` —— 与真机一致的双投递。`with_simulated_ime`（`platform/keystroke.rs:268`）
//! 会给无修饰键的 space / tab / enter 补上 key_char，因此控制串丢掉的分支同样被覆盖。
//!
//! 真机侧依据（官方 gpui 0.3.0）：Windows `gpui_platform_windows/src/events.rs:1688-1698` 用
//! `is_control()` 把控制字符挡在 `key_char` 之外（空格 0x20 不在排除之列），文本投递统一经
//! `key_char` 走核心层。X11 / Wayland / macOS 的旧行号是 gpui-pre 0.3.14 时代的观测值——
//! 平台层已拆到 `gpui_platform_{linux,macos}`，本机没有那两个 crate 的源码，行号待复核。

use gpui::{
    AppContext, Entity, EntityInputHandler, Focusable, KeyDownEvent, Keystroke, Modifiers,
    TestAppContext, VisualTestContext,
};
use gpui_widgets::Terminal;

/// 起一个只放 Terminal 的测试窗口，把 `on_input` 收到的字节累加进 collector，然后在其中执行 `run`。
fn with_terminal(
    cx: &mut TestAppContext,
    run: impl FnOnce(&Entity<Terminal>, &Entity<Vec<u8>>, &mut VisualTestContext),
) {
    let received = cx.new(|_| Vec::<u8>::new());
    let collector = received.clone();
    let (terminal, vcx) = cx.add_window_view(|_window, cx| {
        Terminal::new(cx).id("matrix").on_input(move |data, _window, app| {
            collector.update(app, |buf, _| buf.extend_from_slice(data));
        })
    });
    let handle = terminal.read_with(vcx, |term, cx| term.focus_handle(cx));
    vcx.update(|window, app| window.focus(&handle, app));
    vcx.run_until_parked();
    run(&terminal, &received, vcx);
}

/// 平台侧单独投递文本（IME 提交、候选确认、程序化 insertText）。
fn feed(terminal: &Entity<Terminal>, vcx: &mut VisualTestContext, text: &str) {
    terminal.update_in(vcx, |term, window, cx| {
        term.replace_text_in_range(None, text, window, cx)
    });
    // `emit` 经 `window.defer` 投递，跑空任务队列后才落到 on_input。
    vcx.run_until_parked();
}

/// 只派发 keydown、不做平台文本补投 —— 用于建模「输入法吃掉了 WM_CHAR」。
/// `simulate_event` 走 `TestWindow::simulate_input`（`platform/test/window.rs:361`），
/// 只把这一条事件送进窗口回调，不含 `dispatch_keystroke` 的文本注入。
fn keydown_only(vcx: &mut VisualTestContext, key: &str, key_char: Option<&str>, mods: Modifiers) {
    vcx.simulate_event(KeyDownEvent {
        keystroke: Keystroke {
            modifiers: mods,
            key: key.into(),
            key_char: key_char.map(str::to_string),
        },
        is_held: false,
        prefer_character_input: false,
    });
}

fn mark(terminal: &Entity<Terminal>, vcx: &mut VisualTestContext, text: &str) {
    terminal.update_in(vcx, |term, window, cx| {
        term.replace_and_mark_text_in_range(None, text, None, window, cx)
    });
    vcx.run_until_parked();
}

fn set_mods(vcx: &mut VisualTestContext, mods: Modifiers) {
    vcx.update(|window, _| window.set_modifiers(mods));
}

/// 取走并清空已收到的字节。
fn taken(received: &Entity<Vec<u8>>, vcx: &mut VisualTestContext) -> Vec<u8> {
    vcx.run_until_parked();
    let bytes = received.read_with(vcx, |buf, _| buf.clone());
    received.update(vcx, |buf, _| buf.clear());
    bytes
}

const NO_BYTES: &[u8] = &[];

// ---------------------------------------------------- 一次按键 = keydown + 平台投递

#[gpui::test]
fn terminal_letter_keydown_plus_platform_text_emits_once(cx: &mut TestAppContext) {
    with_terminal(cx, |_terminal, received, vcx| {
        vcx.simulate_keystrokes("a->a");
        assert_eq!(taken(received, vcx), "a".as_bytes());
    });
}

#[gpui::test]
fn terminal_printable_matrix_emits_one_copy_each(cx: &mut TestAppContext) {
    with_terminal(cx, |_terminal, received, vcx| {
        // 字母 / 数字 / 标点 / Shift 符号 / 空格：成对事件后各只应留一份。
        for (stroke, text) in [
            ("z->z", "z"),
            ("7->7", "7"),
            ("slash->/", "/"),
            ("shift-1->!", "!"),
            ("shift-2->@", "@"),
            // space 的 key_char 由 with_simulated_ime 补上，投递口径与真机一致。
            ("space", " "),
        ] {
            vcx.simulate_keystrokes(stroke);
            assert_eq!(
                taken(received, vcx),
                text.as_bytes(),
                "按键 {stroke} 应当只发一份 {text:?}"
            );
        }
    });
}

#[gpui::test]
fn terminal_space_is_owned_by_the_text_path(cx: &mut TestAppContext) {
    // 空格 0x20 不是控制字符：Windows WM_CHAR 与 X11 key_char 都会投递它，
    // keydown 侧再发就是双份，所以它必须完全交给文本投递路径。
    with_terminal(cx, |terminal, received, vcx| {
        keydown_only(vcx, "space", Some(" "), Modifiers::none());
        assert_eq!(taken(received, vcx), NO_BYTES, "keydown 不得代发空格");
        feed(terminal, vcx, " ");
        assert_eq!(taken(received, vcx), " ".as_bytes());
    });
}

#[gpui::test]
fn terminal_key_repeat_still_emits_one_char_per_frame(cx: &mut TestAppContext) {
    // 长按连打（key repeat）是 3 对独立事件，必须收到 3 份，不得被合并。
    with_terminal(cx, |_terminal, received, vcx| {
        for _ in 0..3 {
            vcx.simulate_keystrokes("a->a");
        }
        assert_eq!(taken(received, vcx), "aaa".as_bytes());
    });
}

#[gpui::test]
fn terminal_repeated_platform_text_is_not_merged(cx: &mut TestAppContext) {
    with_terminal(cx, |terminal, received, vcx| {
        feed(terminal, vcx, "a");
        feed(terminal, vcx, "a");
        feed(terminal, vcx, "ll");
        assert_eq!(taken(received, vcx), "aall".as_bytes());
    });
}

#[gpui::test]
fn terminal_multibyte_and_emoji_pass_through(cx: &mut TestAppContext) {
    with_terminal(cx, |terminal, received, vcx| {
        vcx.simulate_keystrokes("a->中");
        assert_eq!(taken(received, vcx), "中".as_bytes());
        feed(terminal, vcx, "🚀");
        assert_eq!(taken(received, vcx), "🚀".as_bytes());
        feed(terminal, vcx, "");
        assert_eq!(taken(received, vcx), NO_BYTES, "空文本不写字节");
    });
}

// ---------------------------------------------------------------------- IME

#[gpui::test]
fn terminal_ime_commit_does_not_leak_first_letter(cx: &mut TestAppContext) {
    // 现象 3：打「你好」时首字母 n 的 keydown 带着 ToUnicode 出来的 "n"，但 IME 吃掉了
    // TranslateMessage（无 WM_CHAR），随后才有 composition 与提交。
    with_terminal(cx, |terminal, received, vcx| {
        keydown_only(vcx, "n", Some("n"), Modifiers::none());
        assert_eq!(taken(received, vcx), NO_BYTES, "首字母不得漏进 PTY");
        mark(terminal, vcx, "n");
        assert_eq!(taken(received, vcx), NO_BYTES, "预编辑不写 PTY");
        feed(terminal, vcx, "你好");
        assert_eq!(taken(received, vcx), "你好".as_bytes());
    });
}

#[gpui::test]
fn terminal_ime_candidate_keys_are_not_sent_to_pty(cx: &mut TestAppContext) {
    // 候选导航期间 ↑↓ / PgUp / PgDn 属于输入法，不该落到远端。
    with_terminal(cx, |terminal, received, vcx| {
        mark(terminal, vcx, "n");
        taken(received, vcx);
        for stroke in ["up", "down", "pageup", "pagedown"] {
            vcx.simulate_keystrokes(stroke);
            assert_eq!(taken(received, vcx), NO_BYTES, "{stroke} 应留给输入法");
        }
    });
}

// ------------------------------------------------------- 控制键与转义序列

#[gpui::test]
fn terminal_control_keys_keep_single_emit_semantics(cx: &mut TestAppContext) {
    with_terminal(cx, |_terminal, received, vcx| {
        let cases: &[(&str, &str)] = &[
            ("enter", "\r"),
            ("tab", "\t"),
            ("backspace", "\u{7f}"),
            ("escape", "\u{1b}"),
            ("up", "\u{1b}[A"),
            ("down", "\u{1b}[B"),
            ("right", "\u{1b}[C"),
            ("left", "\u{1b}[D"),
            ("home", "\u{1b}[H"),
            ("end", "\u{1b}[F"),
            ("pageup", "\u{1b}[5~"),
            ("pagedown", "\u{1b}[6~"),
            ("delete", "\u{1b}[3~"),
            ("insert", "\u{1b}[2~"),
        ];
        for (stroke, expect) in cases {
            vcx.simulate_keystrokes(stroke);
            assert_eq!(
                taken(received, vcx),
                expect.as_bytes(),
                "按键 {stroke} 的转义序列"
            );
        }
    });
}

#[gpui::test]
fn terminal_platform_control_text_is_dropped(cx: &mut TestAppContext) {
    // macOS 的 Return / Tab 会额外走一次 insertText（\n、\t）；这些键由 keydown 的转义序列负责，
    // 纯控制串一律丢掉才不会双发。
    with_terminal(cx, |terminal, received, vcx| {
        for text in ["\r", "\n", "\t", "\u{7f}", "\u{1b}", "\u{3}"] {
            feed(terminal, vcx, text);
            assert_eq!(taken(received, vcx), NO_BYTES, "控制串 {text:?} 不应二次写 PTY");
        }
        // 含可打印字符的提交照常写出（IME 句子带换行、程序化插入都不受影响）。
        feed(terminal, vcx, "a\nb");
        assert_eq!(taken(received, vcx), "a\nb".as_bytes());
    });
}

#[gpui::test]
fn terminal_ctrl_letters_emit_control_codes(cx: &mut TestAppContext) {
    with_terminal(cx, |terminal, received, vcx| {
        for (stroke, code) in [
            ("ctrl-a", 0x01u8),
            ("ctrl-c", 0x03),
            ("ctrl-d", 0x04),
            ("ctrl-l", 0x0c),
        ] {
            vcx.simulate_keystrokes(stroke);
            assert_eq!(taken(received, vcx), vec![code], "按键 {stroke} 的控制码");
        }
        // Windows 的 Ctrl+字母还会投 WM_CHAR（同码），这里再兜一层防双发。
        vcx.simulate_keystrokes("ctrl-c");
        feed(terminal, vcx, "\u{3}");
        assert_eq!(taken(received, vcx), vec![0x03]);
    });
}

#[gpui::test]
fn terminal_local_shortcuts_emit_nothing(cx: &mut TestAppContext) {
    with_terminal(cx, |_terminal, received, vcx| {
        // Ctrl+Shift+A 全选、Ctrl+Shift+F 搜索、Ctrl+Shift+L 清屏、Shift+PgUp/PgDn 翻阅：本地动作。
        for stroke in [
            "ctrl-shift-a",
            "ctrl-shift-f",
            "ctrl-shift-l",
            "shift-pageup",
            "shift-pagedown",
        ] {
            vcx.simulate_keystrokes(stroke);
            assert_eq!(taken(received, vcx), NO_BYTES, "{stroke} 不应写字节");
        }
    });
}

// ---------------------------------------------------------------------- Alt

#[gpui::test]
fn terminal_alt_key_emits_escape_prefix_once(cx: &mut TestAppContext) {
    // X11/Wayland：Alt 组合不在平台文本投递范围内（要求修饰键 ⊆ shift），keydown 的 ESC 前缀
    // 是唯一入口；macOS 的 insertText 会投 option 字符（Option+3 → £），按统一 Alt=Meta 口径丢掉。
    with_terminal(cx, |terminal, received, vcx| {
        set_mods(vcx, Modifiers::alt());
        keydown_only(vcx, "m", Some("m"), Modifiers::alt());
        assert_eq!(taken(received, vcx), "\u{1b}m".as_bytes());
        feed(terminal, vcx, "m");
        assert_eq!(taken(received, vcx), NO_BYTES, "Alt 组合的 option 字符应丢弃");
        // Alt+Enter 仍由转义序列表负责，不会额外加 ESC 前缀。
        keydown_only(vcx, "enter", None, Modifiers::alt());
        assert_eq!(taken(received, vcx), "\r".as_bytes());
    });
}

#[gpui::test]
fn terminal_plain_text_still_emits_when_alt_not_held(cx: &mut TestAppContext) {
    with_terminal(cx, |terminal, received, vcx| {
        set_mods(vcx, Modifiers::alt());
        set_mods(vcx, Modifiers::none());
        feed(terminal, vcx, "x");
        assert_eq!(taken(received, vcx), "x".as_bytes());
    });
}

#[gpui::test]
fn terminal_altgr_text_is_not_dropped(cx: &mut TestAppContext) {
    // AltGr = Ctrl+Alt：Windows 会投递 altgr 字符（如德语 @），守卫只认「Alt 且非 Ctrl」，
    // 因此这份文本必须照常写出去。
    with_terminal(cx, |terminal, received, vcx| {
        let altgr = Modifiers {
            control: true,
            alt: true,
            ..Modifiers::none()
        };
        set_mods(vcx, altgr);
        feed(terminal, vcx, "@");
        assert_eq!(taken(received, vcx), "@".as_bytes());
    });
}

// ---------------------------------------------------------------------- 其它

#[gpui::test]
fn terminal_paste_path_unaffected(cx: &mut TestAppContext) {
    with_terminal(cx, |terminal, received, vcx| {
        terminal.update_in(vcx, |term, window, cx| {
            term.paste_text("a\nb", window, cx)
        });
        assert_eq!(taken(received, vcx), "a\rb".as_bytes());
    });
}

#[gpui::test]
fn terminal_text_still_arrives_while_scrolled_or_cursor_hidden(cx: &mut TestAppContext) {
    // 文本入口从 keydown 挪到平台投递后，input handler 必须常驻（只要聚焦）：
    // 翻阅回滚或隐藏光标（如 sudo 密码提示）时也得收得到字。
    with_terminal(cx, |terminal, received, vcx| {
        terminal.update_in(vcx, |term, _window, cx| {
            for i in 0..80 {
                term.write_str(&format!("line {i}\r\n"), cx);
            }
            term.set_scroll_offset(20, cx);
            term.write(b"\x1b[?25l", cx);
        });
        assert!(!terminal.read_with(vcx, |term, _| term.cursor_visible()));
        assert!(terminal.read_with(vcx, |term, _| term.scroll_offset()) > 0);
        feed(terminal, vcx, "p");
        assert_eq!(taken(received, vcx), "p".as_bytes());
    });
}

#[test]
fn terminal_keydown_source_has_no_printable_emit() {
    // 验收 ②：on_key_down 里除 Alt 分支外不得再用 key_char 发文本。
    let src = include_str!("../src/custom/terminal.rs");
    let start = src.find("fn on_key_down(").expect("on_key_down 入口");
    let end = start
        + src[start..]
            .find("impl EntityInputHandler for Terminal")
            .expect("EntityInputHandler 段落");
    let body = &src[start..end];
    assert!(
        !body.contains("emit(ch.as_bytes()"),
        "keydown 里仍直接发送 key_char 文本"
    );
    assert!(
        !body.contains("\"space\" =>"),
        "空格应交给平台文本投递，不能留在转义序列表里"
    );
    // key_char 只允许出现在 Ctrl+字母 与 Alt 前缀两处。
    assert_eq!(
        body.matches(".key_char").count(),
        2,
        "keydown 里 key_char 的用法超出预期"
    );
}
