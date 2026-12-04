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
        let Some(entry) = cx
            .global::<Coordinator>()
            .stacks
            .get(&window.window_handle().window_id())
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
        scope,
        end,
        restore,
        initial,
        keyboard_closable,
        on_close,
    });
    let weak_session = session.downgrade();
    let release_window_id = window_id;
    session.update(cx, |state, cx| {
        state.registered = true;
        state.pending_focus = true;
        if state.release_subscription.is_none() {
            state.release_subscription =
                Some(
                    cx.observe_release_in(&session, window, move |_, state, window, cx| {
                        if state.registered {
                            remove_entry(cx, state.generation, window, true);
                        }
                        let key = state.key.clone();
                        let coordinator = cx.global_mut::<Coordinator>();
                        if coordinator
                            .sessions
                            .get(&(release_window_id, key.clone()))
                            .is_some_and(|stored| stored == &weak_session)
                        {
                            coordinator.sessions.remove(&(release_window_id, key));
                        }
                    }),
                );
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

fn remove_entry(
    cx: &mut App,
    generation: u64,
    window: &mut Window,
    restore: bool,
) -> Option<(Entry, bool)> {
    let window_id = window.window_handle().window_id();
    let (entry, was_top) = {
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
        (entry, was_top)
    };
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
    use super::{TabCorrection, should_restore, tab_correction};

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

    #[test]
    fn focus_scope_restore_respects_remaining_overlay_generation() {
        assert!(should_restore(None, 2));
        assert!(should_restore(Some(1), 2));
        assert!(!should_restore(Some(2), 2));
        assert!(!should_restore(Some(3), 2));
    }
}
