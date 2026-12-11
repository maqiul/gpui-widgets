//! 图片预览浮层：多图浏览、缩放、拖动平移与 90° 旋转。
//!
//! 宿主在根视图最后渲染一个 [`ImagePreviewState`] 实体即可（根视图需 `.relative()`，
//! 与 Modal 相同的覆盖约定），调用 [`ImagePreviewState::open`] 打开预览。
//! 远程图片复用 [`RemoteImageCache`] 的解码结果；本地文件、内嵌资产与 SVG 在后台解码。

use std::{collections::HashMap, path::PathBuf, rc::Rc, time::Duration};

use gpui::{
    AnyElement, App, Context, CursorStyle, ElementId, Entity, FocusHandle, Focusable,
    ImageSource, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement, Pixels, Point, Render, RenderImage, Resource, Role,
    SharedString, Styled, Task, Window, canvas, div, prelude::*, px,
};

use crate::a11y::{self, Semantics};
use crate::display::remote_image::decode_image_bytes;
use crate::feedback::focus_scope::{
    OverlayCloser, OverlayInitialFocus, focus_scope, overlay_instance_index,
};
use crate::{ImageView, RemoteImageCache, motion, theme};

const MIN_ZOOM: f32 = 1.0;
const MAX_ZOOM: f32 = 4.0;
const ZOOM_STEP: f32 = 1.25;
const MAX_DECODE_BYTES: usize = 64 * 1024 * 1024;

/// 预览项：图片来源与替代文本。
#[derive(Clone)]
pub struct ImagePreviewItem {
    source: ImageSource,
    alt: SharedString,
}

impl ImagePreviewItem {
    pub fn new(source: impl Into<ImageSource>) -> Self {
        Self {
            source: source.into(),
            alt: "图片".into(),
        }
    }

    pub fn from_file(path: impl AsRef<std::path::Path>) -> Self {
        Self::new(path.as_ref().to_path_buf())
    }

    pub fn from_render(image: std::sync::Arc<RenderImage>) -> Self {
        Self::new(ImageSource::Render(image))
    }

    /// 按地址创建：http(s) 与 `data:` 走 URL 加载，其余按本地文件路径处理。
    pub fn from_src(src: impl AsRef<str>) -> Self {
        let src = src.as_ref();
        if src.contains("://") || src.starts_with("data:") {
            Self::new(src.to_string())
        } else {
            Self::from_file(src)
        }
    }

    pub fn alt(mut self, alt: impl Into<SharedString>) -> Self {
        self.alt = alt.into();
        self
    }
}

/// 图片预览浮层（Entity）。
///
/// ```ignore
/// let preview = cx.new(|cx| ImagePreviewState::new(cx));
/// let preview_for_markdown = preview.clone();
/// Markdown::new(text)
///     .on_image(move |src, alt, _, cx| {
///         let items = vec![ImagePreviewItem::new(src).alt(alt)];
///         preview_for_markdown.update(cx, |preview, cx| preview.open(items, 0, cx));
///     });
/// ```
pub struct ImagePreviewState {
    items: Vec<ImagePreviewItem>,
    index: usize,
    zoom: f32,
    rotation: u8,
    rotation_busy: bool,
    decoded: HashMap<usize, std::sync::Arc<RenderImage>>,
    rotated: HashMap<(usize, u8), std::sync::Arc<RenderImage>>,
    generation: u64,
    task: Option<Task<()>>,
    pan: Point<Pixels>,
    pan_max: Point<Pixels>,
    view: Rc<std::cell::Cell<(f32, f32)>>,
    focus: FocusHandle,
    drag: Option<(Point<Pixels>, Point<Pixels>)>,
    open: bool,
    key: String,
    /// 最近一次渲染的实例 key（`key` + 帧内实例序号）；关闭回调据此命中本层。
    overlay_key: Option<String>,
    on_close: Rc<dyn Fn(&mut Window, &mut App)>,
    remote_cache: Option<Entity<RemoteImageCache>>,
}

impl ImagePreviewState {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let weak = cx.weak_entity();
        let on_close = Rc::new(move |_: &mut Window, cx: &mut App| {
            let Some(entity) = weak.upgrade() else {
                return;
            };
            entity.update(cx, |this, cx| this.finish_close(cx));
        });
        Self {
            items: Vec::new(),
            index: 0,
            zoom: MIN_ZOOM,
            rotation: 0,
            rotation_busy: false,
            decoded: HashMap::new(),
            rotated: HashMap::new(),
            generation: 0,
            task: None,
            pan: Point::new(px(0.), px(0.)),
            pan_max: Point::new(px(0.), px(0.)),
            view: Rc::new(std::cell::Cell::new((0., 0.))),
            focus: cx.focus_handle(),
            drag: None,
            open: false,
            key: "image-preview".into(),
            overlay_key: None,
            on_close,
            remote_cache: None,
        }
    }

    /// 浮层实例 key；同 id 叠层由帧内实例序号自动区分，无需宿主手工去重。
    pub fn set_id(&mut self, id: impl Into<String>) {
        self.key = id.into();
        self.overlay_key = None;
    }

    /// 设置远程图片缓存；URL 图片旋转将直接复用其解码结果，避免重复下载。
    pub fn set_remote_cache(&mut self, cache: Entity<RemoteImageCache>) {
        self.remote_cache = Some(cache);
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn index(&self) -> usize {
        self.index
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    pub fn rotation(&self) -> u8 {
        self.rotation
    }

    /// 打开预览；`start` 越界时钳制到最后一页。
    pub fn open(
        &mut self,
        items: Vec<ImagePreviewItem>,
        start: usize,
        cx: &mut Context<Self>,
    ) {
        if items.is_empty() {
            return;
        }
        self.items = items;
        self.index = start.min(self.items.len() - 1);
        self.open = true;
        self.zoom = MIN_ZOOM;
        self.rotation = 0;
        self.rotation_busy = false;
        self.drag = None;
        self.generation = self.generation.wrapping_add(1);
        self.task = None;
        self.decoded.clear();
        self.rotated.clear();
        self.pan = Point::new(px(0.), px(0.));
        self.ensure_decoded(self.index, cx);
        cx.notify();
    }

    /// 关闭预览；会移除浮层焦点栈并恢复打开前的焦点。
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = self
            .overlay_key
            .clone()
            .unwrap_or_else(|| self.key.clone());
        let closer = OverlayCloser::new(key, window);
        closer.callback()(window, cx);
    }

    pub fn next(&mut self, cx: &mut Context<Self>) {
        if self.items.len() > 1 {
            self.show(step_index(self.index, self.items.len(), true), cx);
        }
    }

    pub fn previous(&mut self, cx: &mut Context<Self>) {
        if self.items.len() > 1 {
            self.show(step_index(self.index, self.items.len(), false), cx);
        }
    }

    pub fn first(&mut self, cx: &mut Context<Self>) {
        if !self.items.is_empty() {
            self.show(0, cx);
        }
    }

    pub fn last(&mut self, cx: &mut Context<Self>) {
        if !self.items.is_empty() {
            self.show(self.items.len() - 1, cx);
        }
    }

    pub fn zoom_in(&mut self, cx: &mut Context<Self>) {
        self.set_zoom(self.zoom * ZOOM_STEP, cx);
    }

    pub fn zoom_out(&mut self, cx: &mut Context<Self>) {
        self.set_zoom(self.zoom / ZOOM_STEP, cx);
    }

    pub fn reset_zoom(&mut self, cx: &mut Context<Self>) {
        self.set_zoom(MIN_ZOOM, cx);
    }

    pub fn rotate_cw(&mut self, cx: &mut Context<Self>) {
        self.rotate(1, cx);
    }

    pub fn rotate_ccw(&mut self, cx: &mut Context<Self>) {
        self.rotate(-1, cx);
    }

    fn show(&mut self, index: usize, cx: &mut Context<Self>) {
        if index == self.index || self.items.is_empty() {
            return;
        }
        self.index = index;
        self.zoom = MIN_ZOOM;
        self.rotation = 0;
        self.rotation_busy = false;
        self.drag = None;
        self.generation = self.generation.wrapping_add(1);
        self.task = None;
        self.pan = Point::new(px(0.), px(0.));
        self.ensure_decoded(index, cx);
        cx.notify();
    }

    /// 确保当前页有解码结果，缩放/平移才能按真实像素尺寸计算布局。
    fn ensure_decoded(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.decoded.contains_key(&index) {
            return;
        }
        let source = &self.items[index].source;
        if let Some(image) = render_source(source) {
            self.decoded.insert(index, image);
            return;
        }
        let generation = self.generation;
        if let Some(local) = local_source(source) {
            self.spawn_decode(local, (index, 0), generation, cx);
        } else if let Some((cache, resource)) = self.remote_cache.as_ref().and_then(|cache| {
            remote_source(source).map(|resource| (cache.clone(), resource))
        }) {
            if let Some(image) = cache.read(cx).cached_image(&resource) {
                self.decoded.insert(index, image);
            } else {
                self.spawn_cache_wait(cache, resource, (index, 0), generation, cx);
            }
        }
    }

    fn set_zoom(&mut self, zoom: f32, cx: &mut Context<Self>) {
        let zoom = clamp_zoom(zoom);
        if (zoom - self.zoom).abs() < f32::EPSILON {
            return;
        }
        self.zoom = zoom;
        if zoom == MIN_ZOOM {
            self.pan = Point::new(px(0.), px(0.));
        }
        cx.notify();
    }

    fn rotate(&mut self, direction: i8, cx: &mut Context<Self>) {
        if self.items.is_empty() {
            return;
        }
        let rotation = step_rotation(self.rotation, direction > 0);
        if rotation == self.rotation {
            return;
        }
        self.rotation = rotation;
        self.rotation_busy = rotation != 0;
        self.pan = Point::new(px(0.), px(0.));
        self.generation = self.generation.wrapping_add(1);
        self.task = None;
        if rotation == 0 {
            self.rotation_busy = false;
            cx.notify();
            return;
        }
        let key = (self.index, rotation);
        if self.rotated.contains_key(&key) {
            self.rotation_busy = false;
            cx.notify();
            return;
        }
        let generation = self.generation;
        if let Some(image) = self.decoded.get(&self.index).cloned() {
            self.spawn_rotate(image, key, generation, cx);
        } else if let Some((cache, resource)) =
            self.remote_cache.as_ref().and_then(|cache| {
                remote_source(&self.items[self.index].source)
                    .map(|resource| (cache.clone(), resource))
            })
        {
            if let Some(image) = cache.read(cx).cached_image(&resource) {
                self.decoded.insert(self.index, image.clone());
                self.spawn_rotate(image, key, generation, cx);
            } else {
                self.spawn_cache_wait(cache, resource, key, generation, cx);
            }
        } else if let Some(local) = local_source(&self.items[self.index].source) {
            self.spawn_decode(local, key, generation, cx);
        } else {
            self.rotation_busy = false;
        }
        cx.notify();
    }

    fn spawn_decode(
        &mut self,
        local: LocalSource,
        key: (usize, u8),
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        let asset_source = cx.asset_source().clone();
        let svg_renderer = cx.svg_renderer();
        let quarters = key.1;
        let decode = cx.background_executor().spawn(async move {
            let bytes = match local {
                LocalSource::Path(path) => std::fs::read(path).ok(),
                LocalSource::Embedded(name) => asset_source
                    .load(&name)
                    .ok()
                    .flatten()
                    .map(|bytes| bytes.into_owned()),
            };
            let bytes = bytes?;
            let original = decode_image_bytes(&bytes, &svg_renderer, MAX_DECODE_BYTES).ok()?;
            let rotated = rotate_render_image(original.as_ref(), quarters);
            Some((original, rotated))
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = decode.await;
            let Some(this) = this.upgrade() else {
                return;
            };
            this.update(cx, |state, cx| {
                if state.generation != generation {
                    return;
                }
                if let Some((original, rotated)) = result {
                    state.decoded.insert(key.0, original);
                    state.rotated.insert(key, rotated);
                }
                if state.index == key.0 && state.rotation == key.1 {
                    state.rotation_busy = false;
                }
                cx.notify();
            });
        }));
    }

    fn spawn_cache_wait(
        &mut self,
        cache: Entity<RemoteImageCache>,
        resource: Resource,
        key: (usize, u8),
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        let quarters = key.1;
        self.task = Some(cx.spawn(async move |this, cx| {
            let mut image = None;
            for _ in 0..400 {
                if let Some(hit) = cache.update(cx, |cache, _| cache.cached_image(&resource)) {
                    image = Some(hit);
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
            }
            let rotated = match image {
                Some(image) => {
                    let original = image.clone();
                    let rotated = cx
                        .background_executor()
                        .spawn(async move { rotate_render_image(image.as_ref(), quarters) })
                        .await;
                    (original, rotated)
                }
                None => return,
            };
            let Some(this) = this.upgrade() else {
                return;
            };
            this.update(cx, |state, cx| {
                if state.generation != generation {
                    return;
                }
                state.decoded.insert(key.0, rotated.0);
                state.rotated.insert(key, rotated.1);
                if state.index == key.0 && state.rotation == key.1 {
                    state.rotation_busy = false;
                }
                cx.notify();
            });
        }));
    }

    fn spawn_rotate(
        &mut self,
        original: std::sync::Arc<RenderImage>,
        key: (usize, u8),
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        let rotate = cx.background_executor().spawn(async move {
            rotate_render_image(original.as_ref(), key.1)
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let image = rotate.await;
            let Some(this) = this.upgrade() else {
                return;
            };
            this.update(cx, |state, cx| {
                if state.generation != generation {
                    return;
                }
                state.rotated.insert(key, image);
                if state.index == key.0 && state.rotation == key.1 {
                    state.rotation_busy = false;
                }
                cx.notify();
            });
        }));
    }

    fn finish_close(&mut self, cx: &mut Context<Self>) {
        self.open = false;
        self.items.clear();
        self.index = 0;
        self.zoom = MIN_ZOOM;
        self.rotation = 0;
        self.rotation_busy = false;
        self.drag = None;
        self.generation = self.generation.wrapping_add(1);
        self.task = None;
        self.decoded.clear();
        self.rotated.clear();
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let shift = event.keystroke.modifiers.shift;
        match key {
            "left" => {
                self.previous(cx);
                cx.stop_propagation();
            }
            "right" => {
                self.next(cx);
                cx.stop_propagation();
            }
            "home" => {
                self.first(cx);
                cx.stop_propagation();
            }
            "end" => {
                self.last(cx);
                cx.stop_propagation();
            }
            "=" | "+" | "add" | "numpad_add" => {
                self.zoom_in(cx);
                cx.stop_propagation();
            }
            "-" | "_" | "subtract" | "numpad_subtract" => {
                self.zoom_out(cx);
                cx.stop_propagation();
            }
            "0" => {
                self.reset_zoom(cx);
                cx.stop_propagation();
            }
            key if key.eq_ignore_ascii_case("r") => {
                if shift {
                    self.rotate_ccw(cx);
                } else {
                    self.rotate_cw(cx);
                }
                cx.stop_propagation();
            }
            _ => {}
        }
    }

    fn display_image(&self) -> ImageSource {
        if self.rotation != 0
            && let Some(image) = self.rotated.get(&(self.index, self.rotation))
        {
            return ImageSource::Render(image.clone());
        }
        if let Some(image) = self.decoded.get(&self.index) {
            return ImageSource::Render(image.clone());
        }
        self.items[self.index].source.clone()
    }
}

impl Focusable for ImagePreviewState {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ImagePreviewState {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.open || self.items.is_empty() {
            return div().into_any_element();
        }
        let key = format!(
            "{}-i{}",
            self.key,
            overlay_instance_index(&self.key, window, cx)
        );
        self.overlay_key = Some(key.clone());
        let dismiss = OverlayCloser::new(key.clone(), window).callback();
        let item = &self.items[self.index];
        let alt = if item.alt.is_empty() {
            SharedString::from("图片")
        } else {
            item.alt.clone()
        };
        let total = self.items.len();
        let counter: SharedString = format!("{} / {}", self.index + 1, total).into();
        let zoom_label: SharedString = format!("{:.0}%", self.zoom * 100.0).into();
        let rotation_label: Option<SharedString> = (self.rotation != 0).then(|| {
            SharedString::from(format!("已旋转 {}°", self.rotation as u16 * 90))
        });
        let busy = self.rotation_busy;

        let mut toolbar = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .w_full()
            .px(px(16.))
            .py(px(10.))
            .bg(gpui::rgba(0x00000099))
            .on_mouse_down(MouseButton::Left, |_, _, cx: &mut App| cx.stop_propagation())
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .text_sm()
                    .text_color(theme::white())
                    .child(alt.clone()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme::white().opacity(0.75))
                    .child(counter),
            );
        if let Some(rotation) = rotation_label {
            toolbar = toolbar.child(
                div()
                    .text_xs()
                    .text_color(theme::white().opacity(0.75))
                    .child(rotation),
            );
        }
        if busy {
            toolbar = toolbar.child(
                div()
                    .text_xs()
                    .text_color(theme::accent())
                    .child("旋转中…"),
            );
        }

        let mut tools = div().flex().flex_row().items_center().gap_1();
        tools = tools
            .child(preview_button(
                format!("{}-zoom-out", key),
                "−",
                "缩小",
                {
                    let entity = cx.entity();
                    Rc::new(move |_, cx| {
                        entity.update(cx, |state, cx| state.zoom_out(cx));
                    })
                },
            ))
            .child(preview_button(
                format!("{}-zoom-reset", key),
                zoom_label,
                "重置缩放",
                {
                    let entity = cx.entity();
                    Rc::new(move |_, cx| {
                        entity.update(cx, |state, cx| state.reset_zoom(cx));
                    })
                },
            ))
            .child(preview_button(
                format!("{}-zoom-in", key),
                "+",
                "放大",
                {
                    let entity = cx.entity();
                    Rc::new(move |_, cx| {
                        entity.update(cx, |state, cx| state.zoom_in(cx));
                    })
                },
            ))
            .child(preview_button(
                format!("{}-rotate", key),
                "⟳",
                "顺时针旋转 90°",
                {
                    let entity = cx.entity();
                    Rc::new(move |_, cx| {
                        entity.update(cx, |state, cx| state.rotate_cw(cx));
                    })
                },
            ))
            .child(preview_button(
                format!("{}-close", key),
                "✕",
                "关闭预览",
                {
                    let dismiss = dismiss.clone();
                    Rc::new(move |window, cx| dismiss(window, cx))
                },
            ));
        toolbar = toolbar.child(tools);

        let source = self.display_image();
        let intrinsic = match &source {
            ImageSource::Render(data) => {
                let size = data.size(0);
                Some((size.width.0 as f32, size.height.0 as f32))
            }
            _ => None,
        };
        // 视口尺寸在 canvas 预绘制阶段实测；等比缩放与平移由纯函数计算，
        // 不依赖容器的百分比布局——gpui-pre 0.3.14 实测百分比布局会把
        // RenderImage 拉伸，且滚动容器内 zoom>1 时整块内容不绘制；官方 gpui 0.3.0
        // （taffy 0.16）未复核该行为，规避方式按原样保留。
        let (viewport_w, viewport_h) = self.view.get();
        let stage = match intrinsic {
            Some((image_w, image_h)) if viewport_w > 0. && viewport_h > 0. => {
                let (base_w, base_h) = fit_within((image_w, image_h), (viewport_w, viewport_h));
                let (draw_w, draw_h) = (base_w * self.zoom, base_h * self.zoom);
                self.pan_max = Point::new(
                    px(((draw_w - viewport_w) / 2.0).max(0.)),
                    px(((draw_h - viewport_h) / 2.0).max(0.)),
                );
                self.pan = clamp_pan(self.pan, self.pan_max);
                let x = (viewport_w - draw_w) / 2.0 + self.pan.x.as_f32();
                let y = (viewport_h - draw_h) / 2.0 + self.pan.y.as_f32();
                div()
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(draw_w))
                    .h(px(draw_h))
                    .child(
                        ImageView::new(source)
                            .id(format!("{}-image-{}", key, self.index))
                            .alt(alt)
                            .fit_contain()
                            .size_full(),
                    )
                    .into_any_element()
            }
            _ => div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    ImageView::new(source)
                        .id(format!("{}-image-{}", key, self.index))
                        .alt(alt)
                        .fit_contain()
                        .size_full(),
                )
                .into_any_element(),
        };

        let measure = self.view.clone();
        let notify = cx.weak_entity();
        let viewport = div()
            .id(ElementId::Name(format!("{}-viewport", key).into()))
            .relative()
            .flex_1()
            .min_w(px(0.))
            .min_h(px(0.))
            .overflow_hidden()
            .cursor(if self.zoom > MIN_ZOOM {
                CursorStyle::OpenHand
            } else {
                CursorStyle::Arrow
            })
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_drag_start))
            .on_mouse_move(cx.listener(Self::on_drag_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_drag_end))
            .child(stage)
            .child(
                canvas(
                    move |bounds, _, cx| {
                        let size = (bounds.size.width.as_f32(), bounds.size.height.as_f32());
                        if measure.get() != size {
                            measure.set(size);
                            let _ = notify.update(cx, |_, cx| cx.notify());
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            );

        let mut middle = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.))
            .w_full()
            .child(viewport);
        if total > 1 {
            middle = middle
                .child(nav_button(
                    format!("{}-previous", key),
                    "‹",
                    "上一张",
                    true,
                    {
                        let entity = cx.entity();
                        Rc::new(move |_, cx| {
                            entity.update(cx, |state, cx| state.previous(cx));
                        })
                    },
                ))
                .child(nav_button(
                    format!("{}-next", key),
                    "›",
                    "下一张",
                    false,
                    {
                        let entity = cx.entity();
                        Rc::new(move |_, cx| {
                            entity.update(cx, |state, cx| state.next(cx));
                        })
                    },
                ));
        }

        let hint = if total > 1 {
            "← → 浏览 · + − 缩放 · R 旋转 · 拖动平移 · Esc 关闭"
        } else {
            "+ − 缩放 · R 旋转 · 拖动平移 · Esc 关闭"
        };
        let footer = div()
            .flex()
            .items_center()
            .justify_center()
            .w_full()
            .py(px(8.))
            .bg(gpui::rgba(0x00000080))
            .on_mouse_down(MouseButton::Left, |_, _, cx: &mut App| cx.stop_propagation())
            .child(
                div()
                    .text_xs()
                    .text_color(theme::white().opacity(0.7))
                    .child(hint),
            );

        let content = div()
            .id(ElementId::Name(format!("{}-root", key).into()))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(gpui::rgb(0x000000))
            .track_focus(&self.focus)
            .tab_index(0)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(MouseButton::Left, {
                let dismiss = dismiss.clone();
                move |_, window, cx| dismiss(window, cx)
            })
            .child(toolbar)
            .child(middle)
            .child(footer);

        let content = motion::enter(
            format!("{}-enter-{}", key, self.generation),
            content,
            |content, progress| content.opacity(progress),
        );
        let on_close = Some(self.on_close.clone());
        focus_scope(
            key,
            "图片预览",
            content,
            on_close,
            OverlayInitialFocus::Handle(self.focus.clone()),
            true,
            window,
            cx,
        )
    }
}

impl ImagePreviewState {
    fn on_drag_start(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.drag = Some((event.position, self.pan));
        cx.stop_propagation();
    }

    fn on_drag_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some((start, pan)) = self.drag else {
            return;
        };
        if !event.dragging() {
            self.drag = None;
            return;
        }
        let delta = event.position - start;
        self.pan = clamp_pan(Point::new(pan.x + delta.x, pan.y + delta.y), self.pan_max);
        cx.stop_propagation();
        cx.notify();
    }

    fn on_drag_end(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.drag = None;
        cx.notify();
    }
}

fn preview_button(
    id: String,
    glyph: impl Into<SharedString>,
    label: &'static str,
    action: Rc<dyn Fn(&mut Window, &mut App)>,
) -> AnyElement {
    let element = div()
        .id(ElementId::Name(id.clone().into()))
        .h(px(30.))
        .min_w(px(30.))
        .px(px(8.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .text_sm()
        .text_color(theme::white())
        .cursor(CursorStyle::PointingHand)
        .hover(|style| style.bg(theme::white().opacity(0.14)))
        .child(glyph.into());
    let element = a11y::click_void(element, move |window, cx| action(window, cx));
    Semantics::new(Role::Button, label)
        .id(id)
        .apply(element)
        .into_any_element()
}

fn nav_button(
    id: String,
    glyph: &'static str,
    label: &'static str,
    left: bool,
    action: Rc<dyn Fn(&mut Window, &mut App)>,
) -> AnyElement {
    let mut element = div()
        .id(ElementId::Name(id.clone().into()))
        .absolute()
        .top_0()
        .bottom_0()
        .w(px(56.))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(34.))
        .text_color(theme::white())
        .cursor(CursorStyle::PointingHand)
        .hover(|style| style.bg(theme::white().opacity(0.08)))
        .child(glyph)
        .on_mouse_down(MouseButton::Left, |_, _, cx: &mut App| cx.stop_propagation());
    element = if left {
        element.left_0()
    } else {
        element.right_0()
    };
    let element = a11y::click_void(element, move |window, cx| action(window, cx));
    Semantics::new(Role::Button, label)
        .id(id)
        .apply(element)
        .into_any_element()
}

fn clamp_zoom(zoom: f32) -> f32 {
    zoom.clamp(MIN_ZOOM, MAX_ZOOM)
}

/// contain：按比例缩放图像以完整放入容器，返回绘制尺寸。
fn fit_within(image: (f32, f32), bounds: (f32, f32)) -> (f32, f32) {
    if image.0 <= 0. || image.1 <= 0. || bounds.0 <= 0. || bounds.1 <= 0. {
        return (bounds.0.max(0.), bounds.1.max(0.));
    }
    let scale = (bounds.0 / image.0).min(bounds.1 / image.1);
    (image.0 * scale, image.1 * scale)
}

fn step_index(index: usize, len: usize, forward: bool) -> usize {
    if len == 0 {
        return 0;
    }
    let index = index.min(len - 1);
    if forward {
        (index + 1) % len
    } else {
        (index + len - 1) % len
    }
}

fn step_rotation(rotation: u8, forward: bool) -> u8 {
    if forward {
        (rotation + 1) % 4
    } else {
        (rotation + 3) % 4
    }
}

fn clamp_pan(offset: Point<Pixels>, max: Point<Pixels>) -> Point<Pixels> {
    let max_x = max.x.max(px(0.));
    let max_y = max.y.max(px(0.));
    Point::new(
        offset.x.clamp(px(-max_x.as_f32()), max_x),
        offset.y.clamp(px(-max_y.as_f32()), max_y),
    )
}

fn render_source(source: &ImageSource) -> Option<std::sync::Arc<RenderImage>> {
    match source {
        ImageSource::Render(image) => Some(image.clone()),
        _ => None,
    }
}

enum LocalSource {
    Path(PathBuf),
    Embedded(String),
}

fn local_source(source: &ImageSource) -> Option<LocalSource> {
    match source {
        ImageSource::Resource(Resource::Path(path)) => {
            Some(LocalSource::Path(path.to_path_buf()))
        }
        ImageSource::Resource(Resource::Embedded(name)) => {
            Some(LocalSource::Embedded(name.to_string()))
        }
        _ => None,
    }
}

fn remote_source(source: &ImageSource) -> Option<Resource> {
    match source {
        ImageSource::Resource(resource @ Resource::Uri(_)) => Some(resource.clone()),
        _ => None,
    }
}

/// 90° 步进旋转全部帧；像素通道顺序（GPUI 的 BGRA）与帧延时保持不变。
fn rotate_render_image(image: &RenderImage, rotation: u8) -> std::sync::Arc<RenderImage> {
    let rotation = rotation % 4;
    let frames: Vec<image::Frame> = (0..image.frame_count())
        .map(|index| {
            let size = image.size(index);
            let bytes = image
                .as_bytes(index)
                .expect("frame index comes from frame_count")
                .to_vec();
            let buffer = image::RgbaImage::from_raw(
                size.width.0.max(0) as u32,
                size.height.0.max(0) as u32,
                bytes,
            )
            .expect("RenderImage frame dimensions match its buffer");
            let rotated = match rotation {
                1 => image::imageops::rotate90(&buffer),
                2 => image::imageops::rotate180(&buffer),
                _ => image::imageops::rotate270(&buffer),
            };
            image::Frame::from_parts(rotated, 0, 0, image.delay(index))
        })
        .collect();
    std::sync::Arc::new(RenderImage::new(frames))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_image(width: u32, height: u32) -> std::sync::Arc<RenderImage> {
        let buffer = image::RgbaImage::from_pixel(width, height, image::Rgba([1, 2, 3, 255]));
        std::sync::Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]))
    }

    #[test]
    fn image_preview_zoom_clamps() {
        assert_eq!(clamp_zoom(0.2), MIN_ZOOM);
        assert_eq!(clamp_zoom(1.5), 1.5);
        assert_eq!(clamp_zoom(9.0), MAX_ZOOM);
    }

    #[test]
    fn image_preview_index_wraps_both_directions() {
        assert_eq!(step_index(0, 3, true), 1);
        assert_eq!(step_index(2, 3, true), 0);
        assert_eq!(step_index(0, 3, false), 2);
        assert_eq!(step_index(9, 3, true), 0);
        assert_eq!(step_index(0, 0, true), 0);
    }

    #[test]
    fn image_preview_rotation_steps_quarter_turns() {
        assert_eq!(step_rotation(0, true), 1);
        assert_eq!(step_rotation(3, true), 0);
        assert_eq!(step_rotation(0, false), 3);
        assert_eq!(step_rotation(3, false), 2);
    }

    #[test]
    fn image_preview_pan_clamps_symmetrically() {
        let max = Point::new(px(40.), px(20.));
        assert_eq!(
            clamp_pan(Point::new(px(-5.), px(50.)), max),
            Point::new(px(-5.), px(20.))
        );
        assert_eq!(
            clamp_pan(Point::new(px(-99.), px(-99.)), max),
            Point::new(px(-40.), px(-20.))
        );
        assert_eq!(
            clamp_pan(Point::new(px(10.), px(10.)), Point::new(px(0.), px(0.))),
            Point::new(px(0.), px(0.))
        );
    }

    #[test]
    fn image_preview_fit_within_contain() {
        // 竖图放进横框：按高度收缩并居中摆放（尺寸由调用方居中）。
        let (w, h) = fit_within((768., 1024.), (1840., 1380.));
        assert!((w - 1035.).abs() < 0.5 && (h - 1380.).abs() < 0.5);
        // 横图放进更宽的框：按宽度收缩。
        let (w, h) = fit_within((1024., 768.), (2000., 900.));
        assert!((w - 1200.).abs() < 0.5 && (h - 900.).abs() < 0.5);
        // 同比例直接铺满。
        let (w, h) = fit_within((4., 3.), (800., 600.));
        assert_eq!((w, h), (800., 600.));
        // 退化输入不 panic。
        assert_eq!(fit_within((0., 10.), (100., 100.)), (100., 100.));
        assert_eq!(fit_within((10., 20.), (0., 0.)), (0., 0.));
    }

    #[test]
    fn image_preview_rotation_swaps_dimensions() {
        let image = test_image(4, 2);
        let rotated = rotate_render_image(image.as_ref(), 1);
        let size = rotated.size(0);
        assert_eq!(size.width.0, 2);
        assert_eq!(size.height.0, 4);
        let back = rotate_render_image(rotated.as_ref(), 3);
        assert_eq!(back.size(0).width.0, 4);
        assert_eq!(back.size(0).height.0, 2);
    }
}
