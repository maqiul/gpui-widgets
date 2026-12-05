use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
};

use gpui::{
    AnyElement, App, Bounds, Element, ElementId, Entity, FocusHandle, Global, IntoElement,
    LayoutId, Pixels, RenderOnce, Role, SharedString, Style, Subscription, WeakEntity, Window,
    WindowId, div, prelude::*, px,
};

use crate::a11y::Semantics;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum OverlayInitialFocus {
    #[default]
    First,
    Last,
    Handle(FocusHandle),
}

#[doc(hidden)]
pub struct RenderOnceElement<E> {
    pending: Option<E>,
    rendered: Option<AnyElement>,
}

impl<E> RenderOnceElement<E> {
    pub(crate) fn new(element: E) -> Self {
        Self {
            pending: Some(element),
            rendered: None,
        }
    }
}

impl<E: RenderOnce> Element for RenderOnceElement<E> {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut element = self
            .pending
            .take()
            .expect("RenderOnceElement laid out more than once")
            .render(window, cx)
            .into_any_element();
        let layout_id = element.request_layout(window, cx);
        self.rendered = Some(element);
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.rendered
            .as_mut()
            .expect("RenderOnceElement prepainted before layout")
            .prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.rendered
            .as_mut()
            .expect("RenderOnceElement painted before layout")
            .paint(window, cx);
    }
}

#[derive(Clone)]
pub(crate) struct OverlayCloser {
    key: String,
    window_id: WindowId,
}

impl OverlayCloser {
    pub(crate) fn new(key: impl Into<String>, window: &Window) -> Self {
        Self {
            key: key.into(),
            window_id: window.window_handle().window_id(),
        }
    }

    pub(crate) fn callback(&self) -> Rc<dyn Fn(&mut Window, &mut App)> {
        let key = self.key.clone();
        let window_id = self.window_id;
        Rc::new(move |window, cx| request_close(window_id, &key, window, cx))
    }
}

#[derive(Clone)]
struct Entry {
    key: String,
    window_id: WindowId,
    generation: u64,
    /// 浮层所有者的弱引用：元素在树上 ⇔ `FocusActivation` 的 element state 活着 ⇔ Session 活着。
    /// 拦截器据此识别「宿主直接把弹窗摘掉」留下的僵尸条目。
    session: WeakEntity<Session>,
    scope: FocusHandle,
    end: FocusHandle,
    restore: Option<FocusHandle>,
    initial: OverlayInitialFocus,
    keyboard_closable: bool,
    on_close: Option<Rc<dyn Fn(&mut Window, &mut App)>>,
}

#[derive(Default)]
struct Coordinator {
    stacks: HashMap<WindowId, Vec<Entry>>,
    sessions: HashMap<(WindowId, String), WeakEntity<Session>>,
    /// 每窗口每 key 本帧已取过的实例序号；渲染顺序 = 叠放顺序。
    instance_cursors: HashMap<(WindowId, String), usize>,
    /// 上一帧绘制过浮层的窗口；下一帧首次取序号时据此清空游标。
    painted_windows: HashSet<WindowId>,
    next_generation: u64,
    _interceptor: Option<Subscription>,
}

impl Global for Coordinator {}

/// 同窗口同 key 浮层的实例序号（纯计数，渲染顺序 = 叠放顺序）。
///
/// 值组件每帧重建、且允许同标题叠层：element id 与 focus session 都必须带上
/// 实例序号，否则两层共用同一个 Session / element state，Esc、✕、遮罩与 Tab
/// 全部落到最后渲染的一层。序号靠「上一帧 paint 后清空游标」做到跨帧稳定；
/// 栈顶先关（LIFO）不会改变下层序号。
pub(crate) fn overlay_instance_index(key: &str, window: &Window, cx: &mut App) -> usize {
    install_interceptor(cx);
    let window_id = window.window_handle().window_id();
    let coordinator = cx.global_mut::<Coordinator>();
    if coordinator.painted_windows.remove(&window_id) {
        coordinator
            .instance_cursors
            .retain(|(painted_window, _), _| *painted_window != window_id);
    }
    let cursor = coordinator
        .instance_cursors
        .entry((window_id, key.to_owned()))
        .or_insert(0);
    let index = *cursor;
    *cursor += 1;
    index
}

struct Session {
    key: String,
    generation: u64,
    group: isize,
    scope: FocusHandle,
    end: FocusHandle,
    initial: OverlayInitialFocus,
    keyboard_closable: bool,
    on_close: Option<Rc<dyn Fn(&mut Window, &mut App)>>,
    registered: bool,
    pending_focus: bool,
    release_subscription: Option<Subscription>,
}

fn install_interceptor(cx: &mut App) {
    if cx.has_global::<Coordinator>() {
        return;
    }
    let subscription = cx.intercept_keystrokes(|event, window, cx| {
        let window_id = window.window_handle().window_id();
        // 自愈：宿主把弹窗字段直接置空（`xxx = None`）时，退栈只能靠 Session 的释放钩子。
        // 万一还有漏网的僵尸条目，Tab/Esc 会被一个屏幕上并不存在的浮层永久吞掉，
        // 所以按键入口先按「Session 已释放」摘掉它们，顺带把焦点还给弹窗打开前的控件。
        let dead = cx
            .global::<Coordinator>()
            .stacks
            .get(&window_id)
            .map(|stack| {
                stack
                    .iter()
                    .filter(|entry| entry.session.upgrade().is_none())
                    .map(|entry| entry.generation)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for generation in dead {
            remove_entry(cx, generation, window, true);
        }
        let Some(entry) = cx
            .global::<Coordinator>()
            .stacks
            .get(&window_id)
            .and_then(|stack| stack.last())
            .cloned()
        else {
            return;
        };
        let key = event.keystroke.key.as_str();
        if key == "escape" && entry.keyboard_closable {
            cx.stop_propagation();
            request_close(entry.window_id, &entry.key, window, cx);
            return;
        }
        if key != "tab" {
            return;
        }
        cx.stop_propagation();
        if !entry.scope.contains_focused(window, cx) {
            window.focus(&entry.scope, cx);
        }
        let backwards = event.keystroke.modifiers.shift;
        if backwards {
            window.focus_prev(cx);
        } else {
            window.focus_next(cx);
        }
        let focused = window.focused(cx);
        let inside = focused
            .as_ref()
            .is_some_and(|_| entry.scope.contains_focused(window, cx));
        let correction = tab_correction(
            inside,
            focused.as_ref() == Some(&entry.scope),
            focused.as_ref() == Some(&entry.end),
            backwards,
        );
        match correction {
            TabCorrection::Stay => {}
            TabCorrection::First => {
                window.focus(&entry.scope, cx);
                window.focus_next(cx);
                if window.focused(cx).as_ref() == Some(&entry.end) {
                    window.focus(&entry.scope, cx);
                }
            }
            TabCorrection::Last => {
                window.focus(&entry.end, cx);
                window.focus_prev(cx);
                if window.focused(cx).as_ref() == Some(&entry.scope) {
                    window.focus(&entry.end, cx);
                }
            }
        }
    });
    cx.set_global(Coordinator {
        _interceptor: Some(subscription),
        ..Coordinator::default()
    });
}

fn session_for(
    key: String,
    on_close: Option<Rc<dyn Fn(&mut Window, &mut App)>>,
    initial: OverlayInitialFocus,
    keyboard_closable: bool,
    window: &Window,
    cx: &mut App,
) -> Entity<Session> {
    install_interceptor(cx);
    let window_id = window.window_handle().window_id();
    if let Some(session) = cx
        .global::<Coordinator>()
        .sessions
        .get(&(window_id, key.clone()))
        .and_then(WeakEntity::upgrade)
    {
        return session;
    }
    let generation = cx.global::<Coordinator>().next_generation + 1;
    let group = generation.min(isize::MAX as u64) as isize;
    let session = cx.new(|cx| Session {
        key: key.clone(),
        generation,
        group,
        scope: cx.focus_handle().tab_index(isize::MIN).tab_stop(true),
        end: cx.focus_handle().tab_index(isize::MAX).tab_stop(true),
        initial,
        keyboard_closable,
        on_close,
        registered: false,
        pending_focus: false,
        release_subscription: None,
    });
    let coordinator = cx.global_mut::<Coordinator>();
    coordinator.next_generation = generation;
    coordinator
        .sessions
        .insert((window_id, key), session.downgrade());
    session
}

fn register(session: Entity<Session>, window: &mut Window, cx: &mut App) {
    let window_id = window.window_handle().window_id();
    let (key, generation, scope, end, initial, keyboard_closable, on_close) = {
        let session = session.read(cx);
        (
            session.key.clone(),
            session.generation,
            session.scope.clone(),
            session.end.clone(),
            session.initial.clone(),
            session.keyboard_closable,
            session.on_close.clone(),
        )
    };
    let registered = cx
        .global::<Coordinator>()
        .stacks
        .get(&window_id)
        .is_some_and(|stack| stack.iter().any(|entry| entry.generation == generation));
    if registered {
        if let Some(stack) = cx.global_mut::<Coordinator>().stacks.get_mut(&window_id)
            && let Some(entry) = stack
                .iter_mut()
                .find(|entry| entry.generation == generation)
        {
            entry.initial = initial;
            entry.keyboard_closable = keyboard_closable;
            entry.on_close = on_close;
        }
        return;
    }
    let parent_scope = cx
        .global::<Coordinator>()
        .stacks
        .get(&window_id)
        .and_then(|stack| stack.last())
        .map(|parent| parent.scope.clone());
    let restore = window
        .focused(cx)
        .filter(|_| {
            parent_scope
                .as_ref()
                .is_none_or(|parent| parent.contains_focused(window, cx))
        })
        .or(parent_scope);
    let stack = cx
        .global_mut::<Coordinator>()
        .stacks
        .entry(window_id)
        .or_default();
    stack.retain(|entry| entry.key != key);
    stack.push(Entry {
        key,
        window_id,
        generation,
        session: session.downgrade(),
        scope,
        end,
        restore,
        initial,
        keyboard_closable,
        on_close,
    });
    let weak_session = session.downgrade();
    let release_window_id = window_id;
    let window_handle = window.window_handle();
    session.update(cx, |state, cx| {
        state.registered = true;
        state.pending_focus = true;
        if state.release_subscription.is_none() {
            // 这里必须用 `on_release`：它把 `&mut Session` 直接递进回调。
            // 原先的 `cx.observe_release_in(&session, …)` 让 Session 观察自己——gpui 在调用
            // release 回调之前就把实体从引用计数表里摘走了（`App::release_dropped_entities`
            // 先 `EntityMap::take_dropped`），于是回调里那次 `WeakEntity::upgrade` 必然失败，
            // 又被 `Context::observe_release_in` 的 `.ok()` 静默吞掉 ⇒ 退栈钩子永不执行，
            // 宿主把弹窗从元素树上摘掉后，栈里留下一条永远吞 Tab/Esc 的僵尸条目。
            state.release_subscription = Some(cx.on_release(move |state, cx| {
                let (registered, generation, key) =
                    (state.registered, state.generation, state.key.clone());
                let detached = if registered {
                    detach_entry(cx, release_window_id, generation)
                } else {
                    None
                };
                let coordinator = cx.global_mut::<Coordinator>();
                if coordinator
                    .sessions
                    .get(&(release_window_id, key.clone()))
                    .is_some_and(|stored| stored == &weak_session)
                {
                    coordinator.sessions.remove(&(release_window_id, key));
                }
                // 焦点归还需要窗口还在；窗口先关时上面的退栈已经保证栈是干净的。
                let Some((entry, true)) = detached else {
                    return;
                };
                let _ = window_handle.update(cx, |_, window, cx| {
                    schedule_restore(cx, window, entry.restore, generation);
                });
            }));
        }
    });
}

pub(crate) fn focus_scope(
    key: impl Into<String>,
    title: impl Into<SharedString>,
    content: impl IntoElement,
    on_close: Option<Rc<dyn Fn(&mut Window, &mut App)>>,
    initial: OverlayInitialFocus,
    keyboard_closable: bool,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let key = key.into();
    let session = session_for(
        key.clone(),
        on_close.clone(),
        initial.clone(),
        keyboard_closable,
        window,
        cx,
    );
    session.update(cx, |state, _| {
        state.initial = initial;
        state.keyboard_closable = keyboard_closable;
        state.on_close = on_close;
    });
    let (scope, end, group) = {
        let session = session.read(cx);
        (session.scope.clone(), session.end.clone(), session.group)
    };
    let scope_id = format!("{key}-focus-scope");
    let end_id = format!("{key}-focus-end");
    let root = Semantics::new(Role::Group, title)
        .id(scope_id.clone())
        .focusable(true)
        .apply(
            div()
                .id(ElementId::Name(scope_id.into()))
                .absolute()
                .inset_0()
                .track_focus(&scope)
                .tab_group()
                .tab_index(group)
                .child(content)
                .child(
                    div()
                        .id(ElementId::Name(end_id.clone().into()))
                        .absolute()
                        .size_0()
                        .track_focus(&end)
                        .tab_index(isize::MAX),
                )
                .child(FocusActivation {
                    key: key.clone(),
                    session: session.clone(),
                }),
        );
    root.into_any_element()
}

/// 显式关掉当前窗口最上面的浮层：退栈 + 执行 `on_close` + 把焦点还给浮层打开前的控件，
/// 与点 ✕ / 遮罩 / Esc 走的是同一条路径。
///
/// 宿主用条件渲染挂弹窗（`if self.xxx { … Modal … }`）时，页脚按钮只把字段置空并不等于关闭：
/// 那只是把元素从树上摘掉，退栈要等 Session 随渲染帧释放，时机不由宿主决定。
/// 想在按下按钮的这一刻就确定性地归还焦点，先调本函数再置空字段。
/// 返回是否真的关掉了浮层（没有浮层时返回 `false`；浮层只按栈顶 LIFO 关闭）。
pub fn close_top_overlay(window: &mut Window, cx: &mut App) -> bool {
    if !cx.has_global::<Coordinator>() {
        return false;
    }
    let window_id = window.window_handle().window_id();
    let Some(key) = cx
        .global::<Coordinator>()
        .stacks
        .get(&window_id)
        .and_then(|stack| stack.last())
        .map(|entry| entry.key.clone())
    else {
        return false;
    };
    request_close(window_id, &key, window, cx);
    true
}

fn request_close(window_id: WindowId, key: &str, window: &mut Window, cx: &mut App) {
    let is_top = cx
        .global::<Coordinator>()
        .stacks
        .get(&window_id)
        .and_then(|stack| stack.last())
        .is_some_and(|entry| entry.key == key);
    if !is_top {
        return;
    }
    let generation = cx
        .global::<Coordinator>()
        .stacks
        .get(&window_id)
        .and_then(|stack| stack.last())
        .map(|entry| entry.generation)
        .unwrap_or_default();
    if let Some((entry, _)) = remove_entry(cx, generation, window, true)
        && let Some(on_close) = entry.on_close
    {
        on_close(window, cx);
    }
}

/// 只退栈、不碰窗口：Session 释放时窗口可能已经先关了，退栈这一步不能依赖窗口句柄还有效。
fn detach_entry(
    cx: &mut App,
    window_id: WindowId,
    generation: u64,
) -> Option<(Entry, bool)> {
    let coordinator = cx.global_mut::<Coordinator>();
    let stack = coordinator.stacks.get_mut(&window_id)?;
    let index = stack
        .iter()
        .position(|entry| entry.generation == generation)?;
    let was_top = index + 1 == stack.len();
    let entry = stack.remove(index);
    if stack.is_empty() {
        coordinator.stacks.remove(&window_id);
    }
    Some((entry, was_top))
}

fn remove_entry(
    cx: &mut App,
    generation: u64,
    window: &mut Window,
    restore: bool,
) -> Option<(Entry, bool)> {
    let window_id = window.window_handle().window_id();
    let (entry, was_top) = detach_entry(cx, window_id, generation)?;
    if restore && was_top {
        schedule_restore(cx, window, entry.restore.clone(), generation);
    }
    Some((entry, was_top))
}

fn schedule_restore(_cx: &mut App, window: &Window, target: Option<FocusHandle>, generation: u64) {
    let Some(target) = target else {
        return;
    };
    window.on_next_frame(move |window, _cx| {
        window.on_next_frame(move |window, cx| {
            let window_id = window.window_handle().window_id();
            let top_generation = cx
                .global::<Coordinator>()
                .stacks
                .get(&window_id)
                .and_then(|stack| stack.last())
                .map(|entry| entry.generation);
            if !should_restore(top_generation, generation) || !target.is_rendered(window) {
                return;
            }
            window.focus(&target, cx);
        });
    });
}

fn should_restore(top_generation: Option<u64>, closed_generation: u64) -> bool {
    top_generation.is_none_or(|top| top < closed_generation)
}

fn focus_initial(entry: Entry, window: &mut Window, cx: &mut App) {
    let is_top = cx
        .global::<Coordinator>()
        .stacks
        .get(&entry.window_id)
        .and_then(|stack| stack.last())
        .is_some_and(|top| top.generation == entry.generation);
    if !is_top {
        return;
    }
    match entry.initial {
        OverlayInitialFocus::First => {
            window.focus(&entry.scope, cx);
            window.focus_next(cx);
            if !entry.scope.contains_focused(window, cx)
                || window.focused(cx).as_ref() == Some(&entry.end)
            {
                window.focus(&entry.scope, cx);
            }
        }
        OverlayInitialFocus::Last => {
            window.focus(&entry.end, cx);
            window.focus_prev(cx);
            if !entry.scope.contains_focused(window, cx)
                || window.focused(cx).as_ref() == Some(&entry.scope)
            {
                window.focus(&entry.end, cx);
            }
        }
        OverlayInitialFocus::Handle(handle) => {
            if handle.is_rendered(window) && entry.scope.contains(&handle, window) {
                window.focus(&handle, cx);
            } else {
                window.focus(&entry.scope, cx);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TabCorrection {
    Stay,
    First,
    Last,
}

fn tab_correction(inside: bool, at_scope: bool, at_end: bool, backwards: bool) -> TabCorrection {
    match (inside, at_scope, at_end, backwards) {
        (false, _, _, _) => TabCorrection::First,
        (true, _, true, false) => TabCorrection::First,
        (true, true, _, true) => TabCorrection::Last,
        _ => TabCorrection::Stay,
    }
}

struct FocusActivation {
    key: String,
    session: Entity<Session>,
}

impl Element for FocusActivation {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(ElementId::Name(
            format!("overlay-focus-activation-{}", self.key).into(),
        ))
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (
            window.request_layout(
                Style {
                    position: gpui::Position::Absolute,
                    size: gpui::Size {
                        width: gpui::Length::Definite(px(0.).into()),
                        height: gpui::Length::Definite(px(0.).into()),
                    },
                    ..Style::default()
                },
                [],
                cx,
            ),
            (),
        )
    }

    fn prepaint(
        &mut self,
        id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let global_id = id.expect("FocusActivation must have a stable element id");
        let session = window.with_element_state(global_id, |existing, _| {
            let session = existing.unwrap_or_else(|| self.session.clone());
            (session.clone(), session)
        });
        register(session.clone(), window, cx);
        let pending = {
            let session = session.read(cx);
            session.pending_focus.then_some(session.generation)
        };
        let Some(generation) = pending else {
            return;
        };
        session.update(cx, |session, _| session.pending_focus = false);
        window.on_next_frame(move |window, cx| {
            let entry = cx
                .global::<Coordinator>()
                .stacks
                .get(&window.window_handle().window_id())
                .and_then(|stack| stack.iter().find(|entry| entry.generation == generation))
                .cloned();
            if let Some(entry) = entry {
                focus_initial(entry, window, cx);
            }
        });
    }

    fn paint(
        &mut self,
        _id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        // layout 早于 paint 完成，下一帧首个 overlay_instance_index 据此重置游标；
        // 不请求额外帧，静止时零开销。
        let window_id = window.window_handle().window_id();
        cx.global_mut::<Coordinator>()
            .painted_windows
            .insert(window_id);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Coordinator, Entry, OverlayInitialFocus, Session, TabCorrection, focus_scope,
        should_restore, tab_correction,
    };
    use gpui::{
        Context, Entity, FocusHandle, IntoElement, ParentElement, Render, Styled,
        TestAppContext, VisualTestContext, div, prelude::*, Window,
    };

    #[test]
    fn focus_scope_tab_inside_stays() {
        assert_eq!(
            tab_correction(true, false, false, false),
            TabCorrection::Stay
        );
        assert_eq!(
            tab_correction(true, false, false, true),
            TabCorrection::Stay
        );
    }

    #[test]
    fn focus_scope_tab_end_wraps_to_first() {
        assert_eq!(
            tab_correction(true, false, true, false),
            TabCorrection::First
        );
    }

    #[test]
    fn focus_scope_shift_tab_scope_wraps_to_last() {
        assert_eq!(tab_correction(true, true, false, true), TabCorrection::Last);
    }

    #[test]
    fn focus_scope_tab_outside_reenters_first() {
        assert_eq!(
            tab_correction(false, false, false, false),
            TabCorrection::First
        );
        assert_eq!(
            tab_correction(false, false, false, true),
            TabCorrection::First
        );
    }

    #[test]
    fn focus_scope_forward_scope_enters_and_backward_end_enters() {
        assert_eq!(
            tab_correction(true, true, false, false),
            TabCorrection::Stay
        );
        assert_eq!(tab_correction(true, false, true, true), TabCorrection::Stay);
    }

    /// 宿主替身：`show` 置 false 就是把浮层从元素树上摘掉（不调 on_close）。
    struct Probe {
        show: Entity<bool>,
        terminal: FocusHandle,
        log: Entity<Vec<String>>,
    }

    impl Render for Probe {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let log = self.log.clone();
            let root = div()
                .size_full()
                .relative()
                .id("probe")
                .track_focus(&self.terminal)
                .focusable()
                .tab_stop(true)
                .on_key_down(move |event, _window, cx| {
                    log.update(cx, |log, _| log.push(event.keystroke.key.clone()));
                });
            if *self.show.read(cx) {
                return root.child(focus_scope(
                    "ProbeKey",
                    "Probe",
                    div().id("probe-body").child("body"),
                    None,
                    OverlayInitialFocus::First,
                    true,
                    _window,
                    cx,
                ));
            }
            root
        }
    }

    /// 测试平台没有真实帧循环：`run_until_parked` 不投递 `Window::on_next_frame` 回调，
    /// 初始焦点与关闭后的焦点归还都要靠 `simulate_next_frame`。
    fn settle(vcx: &mut VisualTestContext) {
        for _ in 0..4 {
            vcx.run_until_parked();
            vcx.update(|window, cx| {
                window.simulate_next_frame(cx);
            });
        }
        vcx.run_until_parked();
    }

    fn stack_len(vcx: &mut VisualTestContext) -> usize {
        let window_id = vcx.update(|window, _| window.window_handle().window_id());
        vcx.update(|_window, cx| {
            cx.global::<Coordinator>()
                .stacks
                .get(&window_id)
                .map_or(0, |stack| stack.len())
        })
    }

    fn sessions_len(vcx: &mut VisualTestContext) -> usize {
        vcx.update(|_window, cx| cx.global::<Coordinator>().sessions.len())
    }

    fn focused_is_terminal(probe: &Entity<Probe>, vcx: &mut VisualTestContext) -> bool {
        let handle = probe.read_with(vcx, |probe, _| probe.terminal.clone());
        vcx.update(|window, cx| window.focused(cx)) == Some(handle)
    }

    fn flag_set(flag: &Entity<bool>, vcx: &mut VisualTestContext, value: bool) {
        flag.update(vcx, |current, cx| {
            *current = value;
            cx.notify();
        });
        settle(vcx);
    }

    fn make_probe(cx: &mut TestAppContext) -> (Entity<Probe>, &mut VisualTestContext) {
        let flag = cx.new(|_| false);
        let log = cx.new(|_| Vec::<String>::new());
        let (flag_for_view, log_for_view) = (flag.clone(), log.clone());
        let (probe, vcx) = cx.add_window_view(move |_window, view_cx| Probe {
            show: flag_for_view.clone(),
            terminal: view_cx.focus_handle(),
            log: log_for_view.clone(),
        });
        (probe, vcx)
    }

    fn open(probe: &Entity<Probe>, vcx: &mut VisualTestContext) {
        let flag = probe.read_with(vcx, |probe, _| probe.show.clone());
        flag_set(&flag, vcx, true);
    }

    fn close_by_unmount(probe: &Entity<Probe>, vcx: &mut VisualTestContext) {
        let flag = probe.read_with(vcx, |probe, _| probe.show.clone());
        flag_set(&flag, vcx, false);
    }

    /// ④ 主案：Session 释放钩子必须真的跑起来。改回 `observe_release_in` 自观察时
    /// 这条必挂（钩子里的 `WeakEntity::upgrade` 必然失败），正好把死代码钉住。
    #[gpui::test]
    fn focus_scope_unmount_releases_stack_and_sessions(cx: &mut TestAppContext) {
        let (probe, vcx) = make_probe(cx);
        let terminal = probe.read_with(vcx, |probe, _| probe.terminal.clone());
        vcx.update(|window, cx| window.focus(&terminal, cx));
        settle(vcx);
        open(&probe, vcx);
        assert_eq!(stack_len(vcx), 1, "浮层挂上后栈里应有一条");
        assert_eq!(sessions_len(vcx), 1, "sessions 表应按 (window,key) 记一份");

        close_by_unmount(&probe, vcx);
        assert_eq!(
            stack_len(vcx),
            0,
            "宿主只置空字段也必须退栈，否则 Tab/Esc 被永久吞掉"
        );
        assert_eq!(sessions_len(vcx), 0, "Session 释放后 sessions 表不能留残项");
        assert!(
            focused_is_terminal(&probe, vcx),
            "退栈要把焦点还给浮层打开前的控件"
        );
    }

    /// 兜底：即使退栈钩子没跑成（僵尸条目），按键入口也要先自愈，把 Tab 放行给宿主。
    #[gpui::test]
    fn focus_scope_prunes_zombie_entry_on_keystroke(cx: &mut TestAppContext) {
        let (probe, vcx) = make_probe(cx);
        let window_id = vcx.update(|window, _| window.window_handle().window_id());
        let terminal = probe.read_with(vcx, |probe, _| probe.terminal.clone());
        let log = probe.read_with(vcx, |probe, _| probe.log.clone());

        // 先正常开关一次，把 Coordinator global（含按键拦截器）建起来。
        // 这里不断言栈已干净：本用例要测的是「存在僵尸条目时按键能否自愈」，
        // 万一退栈钩子失效，多留一条恰好是它该处理的输入。
        open(&probe, vcx);
        close_by_unmount(&probe, vcx);

        // 手工塞一条 Session 已释放、却没退栈的条目：绕过 register，所以不会挂释放钩子。
        let session = vcx.update(|_window, app| {
            app.new(|cx| Session {
                key: "Zombie".into(),
                generation: 9001,
                group: 9001,
                scope: cx.focus_handle().tab_index(isize::MIN).tab_stop(true),
                end: cx.focus_handle().tab_index(isize::MAX).tab_stop(true),
                initial: OverlayInitialFocus::First,
                keyboard_closable: true,
                on_close: None,
                registered: true,
                pending_focus: false,
                release_subscription: None,
            })
        });
        let entry = vcx.update(|_window, cx| {
            let read = session.read(cx);
            Entry {
                key: read.key.clone(),
                window_id,
                generation: read.generation,
                session: session.downgrade(),
                scope: read.scope.clone(),
                end: read.end.clone(),
                restore: Some(terminal.clone()),
                initial: read.initial.clone(),
                keyboard_closable: read.keyboard_closable,
                on_close: None,
            }
        });
        vcx.update(|_window, app| {
            app.global_mut::<Coordinator>()
                .stacks
                .entry(window_id)
                .or_default()
                .push(entry);
        });
        drop(session);
        settle(vcx);
        assert!(
            stack_len(vcx) >= 1,
            "注入的僵尸条目不该在按键之前被悄悄清掉"
        );

        vcx.update(|window, cx| window.focus(&terminal, cx));
        settle(vcx);
        log.update(vcx, |log, _| log.clear());
        vcx.simulate_keystrokes("tab");
        assert_eq!(
            stack_len(vcx),
            0,
            "按键入口必须按「Session 已释放」自愈摘除"
        );
        assert_eq!(
            log.read_with(vcx, |log, _| log.clone()),
            vec!["tab".to_string()],
            "自愈之后 Tab 要放行给宿主"
        );
        assert!(
            focused_is_terminal(&probe, vcx),
            "自愈时把焦点还给条目记录的打开前控件"
        );
    }

    /// 浮层还在树上时，自愈不许把好条目摘掉（验收⑤：陷阱不能放宽）。
    #[gpui::test]
    fn focus_scope_keeps_live_entry_while_overlay_rendered(cx: &mut TestAppContext) {
        let (probe, vcx) = make_probe(cx);
        let terminal = probe.read_with(vcx, |probe, _| probe.terminal.clone());
        let log = probe.read_with(vcx, |probe, _| probe.log.clone());
        open(&probe, vcx);
        vcx.update(|window, cx| window.focus(&terminal, cx));
        settle(vcx);
        log.update(vcx, |log, _| log.clear());

        vcx.simulate_keystrokes("tab");
        assert_eq!(stack_len(vcx), 1, "活条目不能被自愈摘除");
        assert_eq!(
            log.read_with(vcx, |log, _| log.clone()),
            Vec::<String>::new(),
            "浮层在树上时 Tab 不得漏给宿主"
        );
        assert!(!focused_is_terminal(&probe, vcx));
    }


    #[test]
    fn focus_scope_restore_respects_remaining_overlay_generation() {
        assert!(should_restore(None, 2));
        assert!(should_restore(Some(1), 2));
        assert!(!should_restore(Some(2), 2));
        assert!(!should_restore(Some(3), 2));
    }
}
