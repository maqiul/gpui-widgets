//! 浮层退栈回归（0.3.7 ④）：宿主只把弹窗字段置空时，Tab/Esc 不许被全局拦截器永久吞掉。
//!
//! 浮层的 Tab/Esc 抢占是装在 App global 上的拦截器（`src/feedback/focus_scope.rs`），
//! 只要栈里还剩一条 `Entry`，Tab 就被 `stop_propagation` + 焦点拽进一个屏幕上并不存在的
//! 焦点陷阱。原先唯一的退栈钩子用 `Context::observe_release_in` 让 Session 观察自己，
//! 而 gpui 在跑 release 回调前已经把实体摘出引用计数表 ⇒ 回调里的 `WeakEntity::upgrade`
//! 必然失败并被 `.ok()` 吞掉，钩子是死代码。现在文本退栈走 `Context::on_release`
//! （回调直接拿 `&mut Session`），拦截器入口另加「Session 已释放就自愈摘除」的兜底。
//!
//! 状态级断言（`Coordinator.stacks` / `sessions` 是否为空）在 `focus_scope.rs` 的
//! 单元测试里做——这些类型是私有的，集成测试取不到；本文件只走公开 API 的行为口径。

use gpui::{
    Context, Entity, FocusHandle, IntoElement, ParentElement, Render, Styled, TestAppContext,
    VisualTestContext, Window, div, prelude::*,
};
use gpui_widgets::{Modal, close_top_overlay};

/// 宿主替身：`show` 是独立实体，置 false 就是「把弹窗从元素树上摘掉」，
/// 完全等价于 NiceShell 里的 `p.ai.remove_ask = None` / `this.keys_open = false`。
struct Host {
    show: Entity<bool>,
    terminal: FocusHandle,
    log: Entity<Vec<String>>,
}

impl Host {
    fn new(show: Entity<bool>, log: Entity<Vec<String>>, cx: &mut Context<Self>) -> Self {
        Self {
            show,
            terminal: cx.focus_handle(),
            log,
        }
    }
}

impl Render for Host {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let log = self.log.clone();
        let root = div()
            .size_full()
            .relative()
            .id("host")
            .track_focus(&self.terminal)
            .focusable()
            .tab_stop(true)
            .on_key_down(move |event, _window, cx| {
                log.update(cx, |log, _| log.push(event.keystroke.key.clone()));
            });
        if !self.show.read(cx) {
            return root;
        }
        let close_log = self.log.clone();
        let show = self.show.clone();
        root.child(
            Modal::new("Confirm")
                .on_close(move |_window, cx| {
                    close_log.update(cx, |log, _| log.push("on_close".into()));
                    show.update(cx, |value, cx| {
                        *value = false;
                        cx.notify();
                    });
                })
                .child(div().child("body"))
                .footer(div().child("footer")),
        )
    }
}

/// 测试平台没有真实帧循环：`run_until_parked` 只跑绘制，`Window::on_next_frame` 注册的
/// 回调（初始焦点、关闭后的焦点归还）要靠 `simulate_next_frame` 投递。
fn settle(vcx: &mut VisualTestContext) {
    for _ in 0..4 {
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            window.simulate_next_frame(cx);
        });
    }
    vcx.run_until_parked();
}

fn set_show(show: &Entity<bool>, vcx: &mut VisualTestContext, value: bool) {
    show.update(vcx, |current, cx| {
        *current = value;
        cx.notify();
    });
    settle(vcx);
}

fn focus_terminal(host: &Entity<Host>, vcx: &mut VisualTestContext) {
    let handle = host.read_with(vcx, |host, _| host.terminal.clone());
    vcx.update(|window, cx| window.focus(&handle, cx));
    settle(vcx);
}

fn focused_is_terminal(host: &Entity<Host>, vcx: &mut VisualTestContext) -> bool {
    let handle = host.read_with(vcx, |host, _| host.terminal.clone());
    vcx.update(|window, cx| window.focused(cx)) == Some(handle)
}

fn drain_log(log: &Entity<Vec<String>>, vcx: &mut VisualTestContext) -> Vec<String> {
    vcx.run_until_parked();
    let keys = log.read_with(vcx, |log, _| log.clone());
    log.update(vcx, |log, _| log.clear());
    keys
}

/// 测试夹具：`show` / `log` 各留一份句柄，view 里由 `Host` 读取。
struct Fixture {
    show: Entity<bool>,
    log: Entity<Vec<String>>,
}

fn fixture(cx: &mut TestAppContext) -> (Entity<Host>, Fixture, &mut VisualTestContext) {
    let show = cx.new(|_| false);
    let log = cx.new(|_| Vec::<String>::new());
    let show_for_view = show.clone();
    let log_for_view = log.clone();
    let (host, vcx) = cx.add_window_view(move |_window, view_cx| {
        Host::new(show_for_view.clone(), log_for_view.clone(), view_cx)
    });
    (host, Fixture { show, log }, vcx)
}

// ---------------------------------------------------------------- 卸载即退栈（④ 主案）

/// 打开 → 只把字段置空（不调 on_close、不点 ✕）→ 焦点回到终端，Tab 能送到宿主。
#[gpui::test]
fn focus_scope_unmount_returns_focus_and_tab_to_host(cx: &mut TestAppContext) {
    let (host, fix, vcx) = fixture(cx);
    focus_terminal(&host, vcx);
    set_show(&fix.show, vcx, true);
    assert!(
        !focused_is_terminal(&host, vcx),
        "弹窗打开后焦点应被收进焦点陷阱"
    );

    // 宿主写法：只置空，不调任何库内关闭口。
    set_show(&fix.show, vcx, false);
    assert!(
        focused_is_terminal(&host, vcx),
        "卸载后焦点必须还给弹窗打开前的控件"
    );

    drain_log(&fix.log, vcx);
    vcx.simulate_keystrokes("tab");
    assert_eq!(drain_log(&fix.log, vcx), vec!["tab".to_string()]);
}

/// 同一条路径上 Esc 也必须送达终端（vim 退 normal 模式依赖它）。
#[gpui::test]
fn focus_scope_unmount_returns_escape_to_host(cx: &mut TestAppContext) {
    let (host, fix, vcx) = fixture(cx);
    focus_terminal(&host, vcx);
    set_show(&fix.show, vcx, true);
    set_show(&fix.show, vcx, false);

    drain_log(&fix.log, vcx);
    vcx.simulate_keystrokes("escape");
    assert_eq!(drain_log(&fix.log, vcx), vec!["escape".to_string()]);
}

/// 开 5 轮，卸载与 `close_top_overlay` 交替，第 5 轮之后 Tab 仍然要能落到宿主。
#[gpui::test]
fn focus_scope_repeated_open_and_unmount_keeps_tab_working(cx: &mut TestAppContext) {
    let (host, fix, vcx) = fixture(cx);
    for round in 0..5 {
        focus_terminal(&host, vcx);
        set_show(&fix.show, vcx, true);
        if round % 2 == 0 {
            // 只卸载
            set_show(&fix.show, vcx, false);
        } else {
            // 走库的关闭口（on_close 里再把字段置空）
            let closed = vcx.update(|window, cx| close_top_overlay(window, cx));
    settle(vcx);
            assert!(closed, "第 {round} 轮 close_top_overlay 应关掉栈顶浮层");
            vcx.run_until_parked();
        }
        drain_log(&fix.log, vcx);
        focus_terminal(&host, vcx);
        vcx.simulate_keystrokes("tab");
        assert_eq!(
            drain_log(&fix.log, vcx),
            vec!["tab".to_string()],
            "第 {round} 轮之后 Tab 不该被残留条目吞掉"
        );
    }
}

// ---------------------------------------------------------------- 陷阱本身不许放宽

/// 弹窗开着时 Tab 必须仍被关在焦点陷阱里：兜底只摘死条目，不能放行一切。
#[gpui::test]
fn focus_scope_still_traps_tab_while_overlay_open(cx: &mut TestAppContext) {
    let (host, fix, vcx) = fixture(cx);
    focus_terminal(&host, vcx);
    set_show(&fix.show, vcx, true);
    focus_terminal(&host, vcx);

    drain_log(&fix.log, vcx);
    vcx.simulate_keystrokes("tab");
    assert_eq!(
        drain_log(&fix.log, vcx),
        Vec::<String>::new(),
        "浮层在树上时 Tab 不得漏给宿主"
    );
    assert!(
        !focused_is_terminal(&host, vcx),
        "Tab 后焦点应被拽回焦点陷阱内"
    );
}

/// Esc 走拦截器 → `request_close` → `on_close`，与 ✕ / 遮罩同一条路径。
#[gpui::test]
fn focus_scope_escape_closes_top_overlay(cx: &mut TestAppContext) {
    let (host, fix, vcx) = fixture(cx);
    focus_terminal(&host, vcx);
    set_show(&fix.show, vcx, true);

    drain_log(&fix.log, vcx);
    vcx.simulate_keystrokes("escape");
    let keys = drain_log(&fix.log, vcx);
    assert_eq!(keys, vec!["on_close".to_string()]);
    assert!(
        !fix.show.read_with(vcx, |show, _| *show),
        "Esc 应经 on_close 关掉宿主开关"
    );

    focus_terminal(&host, vcx);
    vcx.simulate_keystrokes("tab");
    assert_eq!(drain_log(&fix.log, vcx), vec!["tab".to_string()]);
}

/// 公开退栈口：没有浮层返回 false；有浮层则执行 on_close 并归还焦点。
#[gpui::test]
fn focus_scope_close_top_overlay_reports_and_closes(cx: &mut TestAppContext) {
    let (host, fix, vcx) = fixture(cx);
    focus_terminal(&host, vcx);
    let empty = vcx.update(|window, cx| close_top_overlay(window, cx));
    assert!(!empty, "没有浮层时 close_top_overlay 应返回 false");

    set_show(&fix.show, vcx, true);
    let closed = vcx.update(|window, cx| close_top_overlay(window, cx));
    settle(vcx);
    assert!(closed);
    assert_eq!(
        drain_log(&fix.log, vcx),
        vec!["on_close".to_string()],
        "close_top_overlay 必须跑 on_close"
    );
    assert!(
        !fix.show.read_with(vcx, |show, _| *show),
        "on_close 关掉开关后弹窗应卸载"
    );
    assert!(
        focused_is_terminal(&host, vcx),
        "显式退栈后焦点应还给终端"
    );

    vcx.simulate_keystrokes("tab");
    assert_eq!(drain_log(&fix.log, vcx), vec!["tab".to_string()]);
}

// ---------------------------------------------------------------- 叠层 LIFO

struct StackHost {
    outer: Entity<bool>,
    inner: Entity<bool>,
    terminal: FocusHandle,
    log: Entity<Vec<String>>,
}

impl Render for StackHost {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let log = self.log.clone();
        let mut root = div()
            .size_full()
            .relative()
            .id("stack-host")
            .track_focus(&self.terminal)
            .focusable()
            .tab_stop(true)
            .on_key_down(move |event, _window, cx| {
                log.update(cx, |log, _| log.push(event.keystroke.key.clone()));
            });
        if *self.outer.read(cx) {
            let outer_log = self.log.clone();
            let outer_flag = self.outer.clone();
            root = root.child(
                Modal::new("Outer")
                    .on_close(move |_window, cx| {
                        outer_log.update(cx, |log, _| log.push("close-outer".into()));
                        outer_flag.update(cx, |value, cx| {
                            *value = false;
                            cx.notify();
                        });
                    })
                    .child(div().child("outer body")),
            );
        }
        if *self.inner.read(cx) {
            let inner_log = self.log.clone();
            let inner_flag = self.inner.clone();
            root = root.child(
                Modal::new("Inner")
                    .on_close(move |_window, cx| {
                        inner_log.update(cx, |log, _| log.push("close-inner".into()));
                        inner_flag.update(cx, |value, cx| {
                            *value = false;
                            cx.notify();
                        });
                    })
                    .child(div().child("inner body")),
            );
        }
        root
    }
}

fn set_flag(flag: &Entity<bool>, vcx: &mut VisualTestContext, value: bool) {
    flag.update(vcx, |current, cx| {
        *current = value;
        cx.notify();
    });
    settle(vcx);
}

/// 两层叠放时 `close_top_overlay` 只关栈顶（后渲染的 Inner），外层留在栈里继续拦 Tab。
#[gpui::test]
fn focus_scope_stacked_overlays_close_last_first(cx: &mut TestAppContext) {
    let outer = cx.new(|_| false);
    let inner = cx.new(|_| false);
    let log = cx.new(|_| Vec::<String>::new());
    let (outer_flag, inner_flag, log_for_view) = (outer.clone(), inner.clone(), log.clone());
    let (host, vcx) = cx.add_window_view(move |_window, view_cx| StackHost {
        outer: outer_flag.clone(),
        inner: inner_flag.clone(),
        terminal: view_cx.focus_handle(),
        log: log_for_view.clone(),
    });

    let terminal = host.read_with(vcx, |host, _| host.terminal.clone());
    vcx.update(|window, cx| window.focus(&terminal, cx));
    set_flag(&outer, vcx, true);
    set_flag(&inner, vcx, true);
    drain_log(&log, vcx);

    let closed = vcx.update(|window, cx| close_top_overlay(window, cx));
    settle(vcx);
    assert!(closed);
    assert_eq!(
        drain_log(&log, vcx),
        vec!["close-inner".to_string()],
        "只应关掉栈顶 Inner，外层 Outer 不能一起消失"
    );
    assert!(
        inner.read_with(vcx, |value, _| !*value) && outer.read_with(vcx, |value, _| *value)
    );

    // 外层还在，Tab 仍应被陷阱收走
    vcx.update(|window, cx| window.focus(&terminal, cx));
    vcx.run_until_parked();
    drain_log(&log, vcx);
    vcx.simulate_keystrokes("tab");
    assert_eq!(
        drain_log(&log, vcx),
        Vec::<String>::new(),
        "外层浮层未关时 Tab 不得漏给宿主"
    );

    let closed = vcx.update(|window, cx| close_top_overlay(window, cx));
    settle(vcx);
    assert!(closed);
    assert_eq!(drain_log(&log, vcx), vec!["close-outer".to_string()]);
    focus_host_terminal(&terminal, vcx);
    vcx.simulate_keystrokes("tab");
    assert_eq!(drain_log(&log, vcx), vec!["tab".to_string()]);
}

fn focus_host_terminal(handle: &FocusHandle, vcx: &mut VisualTestContext) {
    vcx.update(|window, cx| window.focus(handle, cx));
    settle(vcx);
}

#[gpui::test]
fn focus_scope_keeps_stack_empty_after_five_rounds(cx: &mut TestAppContext) {
    // 与 repeated 用例同一路径，这里只验证「卸载 → 再挂载」不会把 sessions 表越撑越大。
    let (host, fix, vcx) = fixture(cx);
    for _ in 0..5 {
        set_show(&fix.show, vcx, true);
        set_show(&fix.show, vcx, false);
    }
    focus_terminal(&host, vcx);
    vcx.simulate_keystrokes("tab");
    assert_eq!(drain_log(&fix.log, vcx), vec!["tab".to_string()]);
}
