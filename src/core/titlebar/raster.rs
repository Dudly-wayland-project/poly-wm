//! Bounded background title bar rasterization; compositor buffers stay on the main thread.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::time::{Duration, Instant};

use calloop::{LoopHandle, channel};
use poly_config::{Color, TitleBar, TitleBarButton};
use resvg::{tiny_skia, usvg};
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::MemoryRenderBuffer;
use smithay::utils::{Logical, Size, Transform};

use super::BarGeometry;
use super::theme::{Settings, Theme};
use crate::state::State;

mod frame;

const MAX_CACHE_BYTES: usize = 32 * 1024 * 1024;
const MAX_RASTER_BYTES: usize = 16 * 1024 * 1024;

/// Complete raster identity; screen position and window opacity are GPU state.
///
/// `title` and `style` are shared: the renderer builds a key for every window
/// on every frame, and cloning a `String` plus the button list there would be
/// the only heap allocation left in the common case.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    pub width: i32,
    pub height: i32,
    pub scale: i32,
    pub title: Arc<str>,
    pub style: Arc<TitleBar>,
    pub focused: bool,
    pub maximized: bool,
    pub can_maximize: bool,
    pub hover: Option<TitleBarButton>,
    pub pressed: Option<TitleBarButton>,
    pub radii: [i32; 2],
}

struct Slot {
    key: Key,
    generation: u64,
    buffer: Option<Raster>,
}

/// Pixels and their source size, which can lag the allocation during resizing.
#[derive(Clone)]
pub struct Raster {
    pub buffer: MemoryRenderBuffer,
    pub size: Size<i32, Logical>,
    key: Key,
    // Returned frame clones share the slot's resize plate. Only Cache mutates
    // it, before rendering starts, so RefCell borrows never span a callback.
    resize_background: Rc<RefCell<Option<ResizeBackground>>>,
    bytes: usize,
}

#[derive(Clone, PartialEq, Eq)]
struct ResizeBackgroundKey {
    height: i32,
    scale: i32,
    background: Color,
    radii: [i32; 2],
}

impl ResizeBackgroundKey {
    fn new(key: &Key) -> Self {
        let background = if key.focused {
            key.style.background
        } else {
            key.style.background_unfocused
        };
        let max_radius = key.height.min(key.width / 2).max(0).saturating_mul(100);
        return Self {
            height: key.height,
            scale: key.scale,
            background,
            radii: key.radii.map(|radius| return radius.clamp(0, max_radius)),
        };
    }
}

/// A cached solid plate split into rounded caps and a one-pixel stretch strip.
#[derive(Clone)]
pub(super) struct ResizeBackground {
    key: ResizeBackgroundKey,
    pub left_width: i32,
    pub right_width: i32,
    pub left: Option<MemoryRenderBuffer>,
    pub center: MemoryRenderBuffer,
    pub right: Option<MemoryRenderBuffer>,
    bytes: usize,
}

impl Raster {
    fn new(key: &Key, pixels: &[u8]) -> Self {
        return Self {
            buffer: MemoryRenderBuffer::from_slice(
                pixels,
                Fourcc::Abgr8888,
                (key.width * key.scale, key.height * key.scale),
                key.scale,
                Transform::Normal,
                None,
            ),
            size: (key.width, key.height).into(),
            key: key.clone(),
            resize_background: Rc::new(RefCell::new(None)),
            bytes: pixels.len(),
        };
    }

    fn background_for_resize(&self, key: &Key, budget: usize) -> bool {
        let cache_key = ResizeBackgroundKey::new(key);
        if let Some(cached) = self.resize_background.borrow().as_ref() {
            if cached.key == cache_key && key.width > cached.left_width + cached.right_width {
                return true;
            }
        }
        let _ = self.resize_background.borrow_mut().take();
        let Some(background) = resize_background(key, budget) else {
            return false;
        };
        *self.resize_background.borrow_mut() = Some(background);
        return true;
    }

    fn cached_resize_background(&self, key: &Key) -> Option<ResizeBackground> {
        return self
            .resize_background
            .borrow()
            .as_ref()
            .filter(|cached| {
                return cached.key == ResizeBackgroundKey::new(key)
                    && key.width > cached.left_width + cached.right_width;
            })
            .cloned();
    }

    fn allocated_bytes(&self) -> usize {
        return self.bytes.saturating_add(
            self.resize_background
                .borrow()
                .as_ref()
                .map_or(0, |background| return background.bytes),
        );
    }
}

struct Request {
    slot: (u64, i32),
    key: Key,
    generation: u64,
}

enum Work {
    Rasterize(Request),
    Fonts(usvg::fontdb::Database),
}

enum Reply {
    Ready(Request, Option<Vec<u8>>),
    Changed,
}

/// Main-thread buffers, capped at 32 MiB and 64 output/window pairs.
pub struct Cache {
    sender: SyncSender<Work>,
    slots: HashMap<(u64, i32), Slot>,
    pending: HashSet<(u64, i32)>,
    generation: u64,
    bytes: usize,
    alive: HashSet<u64>,
    pub hover: Option<(u64, TitleBarButton)>,
    pub press: Option<(u64, TitleBarButton)>,
    pub last_click: Option<(
        u64,
        Instant,
        smithay::utils::Point<f64, smithay::utils::Logical>,
    )>,
}

impl Cache {
    pub fn new(handle: &LoopHandle<'static, State>) -> anyhow::Result<Self> {
        let (sender, receiver) = mpsc::sync_channel::<Work>(32);
        let fonts_sender = sender.clone();
        let (reply, events) = channel::channel();
        handle
            .insert_source(events, |event, _, state| {
                if let channel::Event::Msg(reply) = event {
                    state.core.titlebars.accept(reply);
                    state.core.queue_redraw_all();
                }
            })
            .map_err(|err| return anyhow::anyhow!("cannot register title bar helper: {err:?}"))?;
        std::thread::Builder::new()
            .name("poly-titlebars".to_owned())
            .spawn(move || {
                // Off is the default: do not open desktop-settings connections
                // or load fonts unless a frame actually requests pixels.
                let Ok(Work::Rasterize(first)) = receiver.recv() else {
                    return;
                };
                // Portal discovery can wait on D-Bus. Keep it independent of
                // font shaping and window requests, including late Qt titles.
                let settings = watch_settings();
                let mut theme_name = Settings::file_icon_theme();
                let mut theme = Theme::new(theme_name.clone());
                let mut rasterizer = Rasterizer::default();
                let pixels = rasterizer.draw_initial(&first.key, &mut theme);
                if reply.send(Reply::Ready(first, pixels)).is_err() {
                    return;
                }
                if !rasterizer.start_font_scan(fonts_sender) {
                    rasterizer.load_system_fonts();
                    if reply.send(Reply::Changed).is_err() {
                        return;
                    }
                }
                let mut checked = Instant::now();
                loop {
                    let request = receiver.recv_timeout(Duration::from_secs(2));
                    let name = settings
                        .as_ref()
                        .and_then(|(updates, _lifetime)| return updates.try_iter().last());
                    if checked.elapsed() >= Duration::from_secs(2) || name.is_some() {
                        if let Some(name) = name {
                            theme_name = name;
                        }
                        if theme.changed(&theme_name) {
                            theme = Theme::new(theme_name.clone());
                            rasterizer.icons.clear();
                            if reply.send(Reply::Changed).is_err() {
                                break;
                            }
                        }
                        checked = Instant::now();
                    }
                    match request {
                        Ok(Work::Rasterize(request)) => {
                            let pixels = if !rasterizer.system_fonts_loaded {
                                rasterizer.draw_initial(&request.key, &mut theme)
                            } else {
                                rasterizer.draw(&request.key, &mut theme)
                            };
                            if reply.send(Reply::Ready(request, pixels)).is_err() {
                                break;
                            }
                        }
                        Ok(Work::Fonts(fontdb)) => {
                            let mut fontdb = fontdb;
                            if let Some(family) = Rasterizer::load_cjk_font(&mut fontdb) {
                                if rasterizer.cjk_family.is_none() {
                                    rasterizer.cjk_family = Some(family);
                                }
                                rasterizer.cjk_fonts_loaded = true;
                            }
                            rasterizer.cjk_font_checked = true;
                            if let Some(options) = &mut rasterizer.options {
                                options.fontdb = Arc::new(fontdb);
                            }
                            rasterizer.system_fonts_loaded = true;
                            if reply.send(Reply::Changed).is_err() {
                                break;
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => (),
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .map_err(|err| return anyhow::anyhow!("cannot start title bar helper: {err}"))?;
        return Ok(Self {
            sender,
            slots: HashMap::new(),
            pending: HashSet::new(),
            generation: 0,
            bytes: 0,
            alive: HashSet::new(),
            hover: None,
            press: None,
            last_click: None,
        });
    }

    pub fn prune(&mut self, alive: &HashSet<u64>) {
        self.alive.clone_from(alive);
        self.slots
            .retain(|(id, _), _| return self.alive.contains(id));
        self.bytes = self
            .slots
            .values()
            .filter_map(|slot| return slot.buffer.as_ref())
            .map(Raster::allocated_bytes)
            .sum();
        self.hover = self.hover.filter(|(id, _)| return self.alive.contains(id));
        // Keep a captured press until release, even if its window closes: that
        // release must never leak to the client now under the pointer.
    }

    pub fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        // Keep the last image visible while the new theme/style is rasterized.
    }

    pub fn buffer(&mut self, id: u64, key: Key) -> Option<Raster> {
        let slot_id = (id, key.scale);
        if let Some(slot) = self.slots.get(&slot_id) {
            if slot.key == key && slot.generation == self.generation {
                return slot.buffer.clone();
            }
        }
        let fallback = self
            .slots
            .get(&slot_id)
            .and_then(|slot| return slot.buffer.clone())
            .or_else(|| {
                // A first frame must not depend on fonts, theme files or a
                // desktop-settings round trip in the background helper.
                let pixels = placeholder(&key)?;
                return Some(Raster::new(&key, &pixels));
            });
        if let Some(raster) = &fallback {
            if raster.size != (key.width, key.height).into() {
                let plate_bytes = raster.allocated_bytes().saturating_sub(raster.bytes);
                let budget = MAX_CACHE_BYTES.saturating_sub(self.bytes.saturating_sub(plate_bytes));
                let _ = raster.background_for_resize(&key, budget);
                self.bytes = self
                    .slots
                    .values()
                    .filter_map(|slot| return slot.buffer.as_ref())
                    .map(Raster::allocated_bytes)
                    .sum();
            }
        }
        // One request per output/window pair may be in flight. Its completion
        // wakes the next frame, which submits the newest state if it changed.
        if self.pending.contains(&slot_id) {
            return fallback;
        }
        let previous = self
            .slots
            .get(&slot_id)
            .and_then(|slot| return slot.buffer.as_ref())
            .map_or(0, Raster::allocated_bytes);
        let next = fallback.as_ref().map_or(0, Raster::allocated_bytes);
        if (self.slots.len() >= 64 && !self.slots.contains_key(&slot_id))
            || self.bytes.saturating_sub(previous).saturating_add(next) > MAX_CACHE_BYTES
        {
            self.slots.retain(|id, _| return *id == slot_id);
            self.bytes = previous;
        }
        let request = Request {
            slot: slot_id,
            key: key.clone(),
            generation: self.generation,
        };
        match self.sender.try_send(Work::Rasterize(request)) {
            Ok(()) => {
                self.pending.insert(slot_id);
            }
            Err(TrySendError::Full(_)) => return fallback,
            Err(TrySendError::Disconnected(_)) => return fallback,
        }
        self.slots.insert(
            slot_id,
            Slot {
                key,
                generation: self.generation,
                buffer: fallback.clone(),
            },
        );
        self.bytes = self.bytes.saturating_sub(previous).saturating_add(next);
        return fallback;
    }

    fn accept(&mut self, reply: Reply) {
        match reply {
            Reply::Changed => self.invalidate(),
            Reply::Ready(request, pixels) => {
                self.pending.remove(&request.slot);
                if request.generation != self.generation || !self.alive.contains(&request.slot.0) {
                    return;
                }
                let Some(slot) = self.slots.get(&request.slot) else {
                    return;
                };
                if slot.key != request.key {
                    return;
                }
                if let Some(pixels) = pixels {
                    let previous = slot.buffer.as_ref().map_or(0, Raster::allocated_bytes);
                    // Several outstanding replies can fit when requested but
                    // exceed the budget together. Enforce it again on arrival.
                    if self
                        .bytes
                        .saturating_sub(previous)
                        .saturating_add(pixels.len())
                        > MAX_CACHE_BYTES
                    {
                        self.slots.retain(|id, _| return *id == request.slot);
                        self.bytes = previous;
                    }
                    let Some(slot) = self.slots.get_mut(&request.slot) else {
                        return;
                    };
                    let key = &slot.key;
                    self.bytes = self.bytes.saturating_sub(previous);
                    slot.buffer = Some(Raster::new(key, &pixels));
                    let current = slot.buffer.as_ref().map_or(0, Raster::allocated_bytes);
                    self.bytes += current;
                }
            }
        }
    }
}

/// The lifetime channel stops settings monitoring when the raster worker exits.
fn watch_settings() -> Option<(mpsc::Receiver<String>, mpsc::Sender<()>)> {
    let (sender, updates) = mpsc::sync_channel(1);
    let (lifetime, stopped) = mpsc::channel();
    match std::thread::Builder::new()
        .name("poly-titlebar-settings".to_owned())
        .spawn(move || {
            let settings = Settings::new();
            loop {
                match sender.try_send(settings.icon_theme()) {
                    Ok(()) | Err(TrySendError::Full(_)) => (),
                    Err(TrySendError::Disconnected(_)) => return,
                }
                match stopped.recv_timeout(Duration::from_secs(2)) {
                    Err(mpsc::RecvTimeoutError::Timeout) => (),
                    Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
        }) {
        Ok(_) => return Some((updates, lifetime)),
        Err(err) => {
            tracing::warn!("cannot monitor title bar desktop settings: {err}");
            return None;
        }
    }
}

fn pixel_bytes(key: &Key) -> usize {
    return (key.width.max(0) as usize)
        .saturating_mul(key.height.max(0) as usize)
        .saturating_mul(key.scale.max(1) as usize)
        .saturating_mul(key.scale.max(1) as usize)
        .saturating_mul(4);
}

fn paint(color: Color) -> tiny_skia::Paint<'static> {
    let mut paint = tiny_skia::Paint::default();
    paint.set_color_rgba8(color.r, color.g, color.b, color.a);
    return paint;
}

fn resize_background(key: &Key, budget: usize) -> Option<ResizeBackground> {
    if key.width <= 0 || key.height <= 0 || !(1..=4).contains(&key.scale) {
        return None;
    }
    let background_key = ResizeBackgroundKey::new(key);
    let [left_radius, right_radius] = background_key
        .radii
        .map(|radius| return radius as f32 / 100.0);
    let left_width = left_radius.ceil() as i32;
    let right_width = right_radius.ceil() as i32;
    let template_width = left_width.checked_add(right_width)?.checked_add(1)?;
    if key.width < template_width {
        return None;
    }
    let template_bytes = (template_width as usize)
        .saturating_mul(key.height as usize)
        .saturating_mul(key.scale as usize)
        .saturating_mul(key.scale as usize)
        .saturating_mul(4);
    if template_bytes > budget || template_bytes > MAX_RASTER_BYTES {
        return None;
    }

    let physical_width = (template_width * key.scale) as u32;
    let physical_height = (key.height * key.scale) as u32;
    let mut pixmap = tiny_skia::Pixmap::new(physical_width, physical_height)?;
    let mut path = tiny_skia::PathBuilder::new();
    path.move_to(left_radius, 0.0);
    path.line_to(template_width as f32 - right_radius, 0.0);
    path.quad_to(
        template_width as f32,
        0.0,
        template_width as f32,
        right_radius,
    );
    path.line_to(template_width as f32, key.height as f32);
    path.line_to(0.0, key.height as f32);
    path.line_to(0.0, left_radius);
    path.quad_to(0.0, 0.0, left_radius, 0.0);
    path.close();
    let path = path.finish()?;
    let transform = tiny_skia::Transform::from_scale(key.scale as f32, key.scale as f32);
    let mut mask = tiny_skia::Mask::new(physical_width, physical_height)?;
    mask.fill_path(&path, tiny_skia::FillRule::Winding, true, transform);
    let background = background_key.background;
    pixmap.fill(tiny_skia::Color::from_rgba8(
        background.r,
        background.g,
        background.b,
        background.a,
    ));
    pixmap.apply_mask(&mask);
    let frame_pixels = pixmap.take();
    let physical_left = (left_width * key.scale) as usize;
    let physical_center = key.scale as usize;
    let physical_right = (right_width * key.scale) as usize;
    let physical_width = physical_width as usize;
    let physical_height = physical_height as usize;
    let left = (left_width > 0).then(|| {
        let pixels = columns(
            &frame_pixels,
            physical_width,
            physical_height,
            0,
            physical_left,
        );
        return MemoryRenderBuffer::from_slice(
            &pixels,
            Fourcc::Abgr8888,
            (left_width * key.scale, key.height * key.scale),
            key.scale,
            Transform::Normal,
            None,
        );
    });
    let center_pixels = columns(
        &frame_pixels,
        physical_width,
        physical_height,
        physical_left,
        physical_center,
    );
    let center = MemoryRenderBuffer::from_slice(
        &center_pixels,
        Fourcc::Abgr8888,
        (key.scale, key.height * key.scale),
        key.scale,
        Transform::Normal,
        None,
    );
    let right = (right_width > 0).then(|| {
        let x = physical_left + physical_center;
        let pixels = columns(
            &frame_pixels,
            physical_width,
            physical_height,
            x,
            physical_right,
        );
        return MemoryRenderBuffer::from_slice(
            &pixels,
            Fourcc::Abgr8888,
            (right_width * key.scale, key.height * key.scale),
            key.scale,
            Transform::Normal,
            None,
        );
    });
    return Some(ResizeBackground {
        key: background_key,
        left_width,
        right_width,
        left,
        center,
        right,
        bytes: template_bytes,
    });
}

fn columns(
    pixels: &[u8],
    frame_width: usize,
    frame_height: usize,
    x: usize,
    width: usize,
) -> Vec<u8> {
    let mut result = Vec::with_capacity(width.saturating_mul(frame_height).saturating_mul(4));
    for y in 0..frame_height {
        let start = (y * frame_width + x) * 4;
        result.extend_from_slice(&pixels[start..start + width * 4]);
    }
    return result;
}

/// Small, deterministic first-frame drawing: no font discovery or file access.
fn placeholder(key: &Key) -> Option<Vec<u8>> {
    if key.width <= 0
        || key.height <= 0
        || !(1..=4).contains(&key.scale)
        || pixel_bytes(key) > MAX_RASTER_BYTES
    {
        return None;
    }
    let mut pixmap = tiny_skia::Pixmap::new(
        (key.width * key.scale) as u32,
        (key.height * key.scale) as u32,
    )?;
    let factor = key.scale as f32;
    let transform = tiny_skia::Transform::from_scale(factor, factor);
    let width = key.width as f32;
    let height = key.height as f32;
    let [left, right] = key.radii.map(|radius| {
        return (radius as f32 / 100.0).clamp(0.0, height.min(width / 2.0));
    });
    let mut path = tiny_skia::PathBuilder::new();
    path.move_to(left, 0.0);
    path.line_to(width - right, 0.0);
    path.quad_to(width, 0.0, width, right);
    path.line_to(width, height);
    path.line_to(0.0, height);
    path.line_to(0.0, left);
    path.quad_to(0.0, 0.0, left, 0.0);
    path.close();
    let path = path.finish()?;
    let mut mask = tiny_skia::Mask::new(pixmap.width(), pixmap.height())?;
    mask.fill_path(&path, tiny_skia::FillRule::Winding, true, transform);
    let style = &key.style;
    let background = if key.focused {
        style.background
    } else {
        style.background_unfocused
    };
    let foreground = if key.focused {
        style.text
    } else {
        style.text_unfocused
    };
    // Fill before masking, so antialiasing is applied only once at the edge.
    pixmap.fill(tiny_skia::Color::from_rgba8(
        background.r,
        background.g,
        background.b,
        background.a,
    ));
    for (button, rect) in BarGeometry::new(key.width, key.height, style).buttons {
        let shade = if key.pressed == Some(button) && key.hover == Some(button) {
            Some(style.pressed)
        } else if key.hover == Some(button) {
            Some(if button == TitleBarButton::Close {
                style.close_hover
            } else {
                style.hover
            })
        } else {
            None
        };
        if let Some(shade) = shade {
            let rect = tiny_skia::Rect::from_xywh(
                rect.loc.x as f32,
                rect.loc.y as f32,
                rect.size.w as f32,
                rect.size.h as f32,
            )?;
            pixmap.fill_rect(rect, &paint(shade), transform, None);
        }
        let pixels = (rect.size.w.min(rect.size.h) - 4).max(8) * key.scale;
        let mut icon = builtin_icon(button, key.maximized, pixels)?;
        let mut foreground = foreground;
        if button == TitleBarButton::Maximize && !key.can_maximize {
            foreground.a /= 3;
        }
        for pixel in icon.data_mut().chunks_exact_mut(4) {
            let alpha = u16::from(pixel[3]) * u16::from(foreground.a) / 255;
            pixel[0] = (u16::from(foreground.r) * alpha / 255) as u8;
            pixel[1] = (u16::from(foreground.g) * alpha / 255) as u8;
            pixel[2] = (u16::from(foreground.b) * alpha / 255) as u8;
            pixel[3] = alpha as u8;
        }
        pixmap.draw_pixmap(
            rect.loc.x * key.scale + (rect.size.w * key.scale - pixels) / 2,
            rect.loc.y * key.scale + (rect.size.h * key.scale - pixels) / 2,
            icon.as_ref(),
            &tiny_skia::PixmapPaint::default(),
            tiny_skia::Transform::identity(),
            None,
        );
    }
    pixmap.apply_mask(&mask);
    return Some(pixmap.take());
}

fn builtin_icon(button: TitleBarButton, restored: bool, pixels: i32) -> Option<tiny_skia::Pixmap> {
    let mut path = tiny_skia::PathBuilder::new();
    match (button, restored) {
        (TitleBarButton::Minimize, _) => {
            path.move_to(4.0, 11.0);
            path.line_to(12.0, 11.0);
        }
        (TitleBarButton::Maximize, false) => {
            path.push_rect(tiny_skia::Rect::from_xywh(4.0, 4.0, 8.0, 8.0)?);
        }
        (TitleBarButton::Maximize, true) => {
            path.move_to(6.0, 4.0);
            path.line_to(6.0, 2.0);
            path.line_to(14.0, 2.0);
            path.line_to(14.0, 10.0);
            path.line_to(12.0, 10.0);
            path.push_rect(tiny_skia::Rect::from_xywh(3.0, 6.0, 8.0, 8.0)?);
        }
        (TitleBarButton::Close, _) => {
            path.move_to(4.0, 4.0);
            path.line_to(12.0, 12.0);
            path.move_to(12.0, 4.0);
            path.line_to(4.0, 12.0);
        }
    }
    let mut pixmap = tiny_skia::Pixmap::new(pixels as u32, pixels as u32)?;
    pixmap.stroke_path(
        &path.finish()?,
        &paint(Color::rgb(255, 255, 255)),
        &tiny_skia::Stroke {
            width: 1.5,
            line_join: tiny_skia::LineJoin::Round,
            ..Default::default()
        },
        tiny_skia::Transform::from_scale(pixels as f32 / 16.0, pixels as f32 / 16.0),
        None,
    );
    return Some(pixmap);
}

#[derive(Default)]
struct Rasterizer {
    options: Option<usvg::Options<'static>>,
    icons: HashMap<(TitleBarButton, bool, i32), Option<(tiny_skia::Pixmap, bool)>>,
    system_fonts_loaded: bool,
    cjk_fonts_loaded: bool,
    cjk_font_checked: bool,
    cjk_family: Option<String>,
}

fn xml(text: &str) -> String {
    return text
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;");
}

fn color(color: Color) -> String {
    return format!("#{:02x}{:02x}{:02x}", color.r, color.g, color.b);
}

impl Rasterizer {
    fn options(&mut self) -> &usvg::Options<'static> {
        return self.options.get_or_insert_with(|| {
            let mut options = usvg::Options::default();
            // A single common face makes the first title visible while the
            // complete system font database is populated after that frame.
            for path in [
                "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
                "/usr/share/fonts/TTF/DejaVuSans.ttf",
                "/usr/share/fonts/dejavu/DejaVuSans.ttf",
                "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
                "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
                "/usr/share/fonts/noto/NotoSans-Regular.ttf",
                "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
            ] {
                if options.fontdb_mut().load_font_file(path).is_ok() {
                    break;
                }
            }
            let family = options.fontdb.faces().find_map(|face| {
                return face.families.first().map(|family| return family.0.clone());
            });
            if let Some(family) = family {
                options.fontdb_mut().set_sans_serif_family(&family);
                options.fontdb_mut().set_serif_family(&family);
            }
            return options;
        });
    }

    fn scan_system_fonts(fontdb: &mut usvg::fontdb::Database) {
        let started = Instant::now();
        let fallback = fontdb
            .family_name(&usvg::fontdb::Family::SansSerif)
            .to_owned();
        fontdb.load_system_fonts();
        // Some Fontconfig aliases resolve back to the generic spelling, which
        // the CSS font database cannot match to a face. Retain the quick font
        // for unresolved generic families and unknown configured font names.
        for family in [usvg::fontdb::Family::SansSerif, usvg::fontdb::Family::Serif] {
            if fontdb
                .query(&usvg::fontdb::Query {
                    families: &[family],
                    ..Default::default()
                })
                .is_none()
            {
                match family {
                    usvg::fontdb::Family::SansSerif => fontdb.set_sans_serif_family(&fallback),
                    usvg::fontdb::Family::Serif => fontdb.set_serif_family(&fallback),
                    _ => (),
                }
            }
        }
        tracing::debug!(
            elapsed_ms = started.elapsed().as_millis(),
            "loaded system fonts for title bars"
        );
    }

    fn start_font_scan(&mut self, sender: SyncSender<Work>) -> bool {
        let mut fontdb = self.options().fontdb.as_ref().clone();
        match std::thread::Builder::new()
            .name("poly-titlebar-fonts".to_owned())
            .spawn(move || {
                Self::scan_system_fonts(&mut fontdb);
                let _ = sender.send(Work::Fonts(fontdb));
            }) {
            Ok(_) => return true,
            Err(err) => {
                tracing::warn!("cannot start title bar font discovery: {err}");
                return false;
            }
        }
    }

    fn load_system_fonts(&mut self) {
        if self.system_fonts_loaded {
            return;
        }
        let Some(options) = &mut self.options else {
            return;
        };
        Self::scan_system_fonts(options.fontdb_mut());
        self.system_fonts_loaded = true;
    }

    fn load_cjk_font(fontdb: &mut usvg::fontdb::Database) -> Option<String> {
        for path in [
            "/usr/share/fonts/TTF/MiSans-Regular.ttf",
            "/usr/share/fonts/truetype/misans/MiSans-Regular.ttf",
            "/usr/share/fonts/misans/MiSans-Regular.ttf",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
            "/usr/share/fonts/wenquanyi/wqy-microhei/wqy-microhei.ttc",
        ] {
            if fontdb.faces().any(|face| {
                return matches!(&face.source, usvg::fontdb::Source::File(file) if file == std::path::Path::new(path));
            }) || fontdb.load_font_file(path).is_ok()
            {
                let faces = fontdb.faces().filter(|face| {
                    return matches!(&face.source, usvg::fontdb::Source::File(file) if file == std::path::Path::new(path));
                });
                let families = faces
                    .flat_map(|face| return face.families.iter().map(|(family, _)| family.clone()))
                    .collect::<Vec<_>>();
                if let Some(family) = families
                    .iter()
                    .find(|family| return family.contains("CJK SC"))
                    .or_else(|| return families.first())
                {
                    return Some(family.clone());
                }
            }
        }
        return None;
    }

    fn cjk_family(&mut self) -> Option<String> {
        if !self.cjk_font_checked {
            self.cjk_font_checked = true;
            self.cjk_family = self
                .options
                .as_mut()
                .and_then(|options| return Self::load_cjk_font(options.fontdb_mut()));
            self.cjk_fonts_loaded = self.cjk_family.is_some();
        }
        return self.cjk_family.clone();
    }

    fn draw_initial(&mut self, key: &Key, theme: &mut Theme) -> Option<Vec<u8>> {
        let family = if key.title.is_ascii() {
            None
        } else {
            self.cjk_family()
        }
        .unwrap_or_else(|| {
            return self
                .options()
                .fontdb
                .family_name(&usvg::fontdb::Family::SansSerif)
                .to_owned();
        });
        let mut fallback = key.clone();
        if family != key.style.font {
            fallback.style = Arc::new(TitleBar {
                font: family,
                ..(*key.style).clone()
            });
        }
        return self.draw(&fallback, theme);
    }

    fn text_svg(key: &Key, text: &str, width: i32, foreground: Color) -> String {
        return format!(
            "<svg xmlns='http://www.w3.org/2000/svg' width='{width}' height='{}'><text x='0' y='{}' font-family='{}' font-size='{}' fill='{}' fill-opacity='{}'>{}</text></svg>",
            key.height,
            (key.height + key.style.font_size) as f32 / 2.0 - 2.0,
            xml(&key.style.font),
            key.style.font_size,
            color(foreground),
            f32::from(foreground.a) / 255.0,
            xml(text)
        );
    }

    fn ellipsized(&mut self, key: &Key, available: i32, foreground: Color) -> String {
        if key.title.trim().is_empty() {
            return String::new();
        }
        let chars: Vec<char> = key.title.chars().take(512).collect();
        let full: String = chars.iter().collect();
        let svg = Self::text_svg(key, &full, 65536, foreground);
        let Some(full_width) = usvg::Tree::from_str(&svg, self.options())
            .ok()
            .map(|tree| return tree.root().abs_bounding_box().width())
        else {
            return String::new();
        };
        if full_width <= 0.0 {
            return String::new();
        }
        if full_width <= available as f32 {
            return full;
        }
        let fits = |this: &mut Self, text: &str| {
            let svg = Self::text_svg(key, text, 65536, foreground);
            return usvg::Tree::from_str(&svg, this.options()).is_ok_and(|tree| {
                let width = tree.root().abs_bounding_box().width();
                return width > 0.0 && width <= available as f32;
            });
        };
        if !fits(self, "…") {
            return String::new();
        }
        let mut low = 0;
        let mut high = chars.len();
        while low < high {
            let middle = (low + high).div_ceil(2);
            let text = chars[..middle].iter().collect::<String>() + "…";
            if fits(self, &text) {
                low = middle;
            } else {
                high = middle - 1;
            }
        }
        return chars[..low].iter().collect::<String>() + "…";
    }

    fn draw(&mut self, key: &Key, theme: &mut Theme) -> Option<Vec<u8>> {
        if key.width <= 0
            || key.height <= 0
            || !(1..=4).contains(&key.scale)
            || pixel_bytes(key) > MAX_RASTER_BYTES
        {
            return None;
        }
        let factor = key.scale as f32;
        let mut pixmap = tiny_skia::Pixmap::new(
            (key.width * key.scale) as u32,
            (key.height * key.scale) as u32,
        )?;
        let style = &key.style;
        let background = if key.focused {
            style.background
        } else {
            style.background_unfocused
        };
        let foreground = if key.focused {
            style.text
        } else {
            style.text_unfocused
        };
        let [left, right] = key.radii.map(|radius| {
            return (radius as f32 / 100.0)
                .min(key.height as f32)
                .min(key.width as f32 / 2.0);
        });
        let width = key.width;
        let height = key.height;
        let path = format!(
            "M {left} 0 H {} Q {width} 0 {width} {right} V {height} H 0 V {left} Q 0 0 {left} 0 Z",
            width as f32 - right
        );
        let mut svg = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' width='{width}' height='{height}'><path d='{path}' fill='{}' fill-opacity='{}'/>",
            color(background),
            f32::from(background.a) / 255.0
        );
        let geometry = BarGeometry::new(width, height, style);
        for (button, rect) in &geometry.buttons {
            let shade = if key.pressed == Some(*button) && key.hover == Some(*button) {
                Some(style.pressed)
            } else if key.hover == Some(*button) {
                Some(if *button == TitleBarButton::Close {
                    style.close_hover
                } else {
                    style.hover
                })
            } else {
                None
            };
            if let Some(shade) = shade {
                svg.push_str(&format!("<rect x='{}' y='{}' width='{}' height='{}' rx='4' fill='{}' fill-opacity='{}'/>", rect.loc.x, rect.loc.y, rect.size.w, rect.size.h, color(shade), f32::from(shade.a) / 255.0));
            }
        }
        svg.push_str("</svg>");
        let tree = usvg::Tree::from_str(&svg, self.options()).ok()?;
        resvg::render(
            &tree,
            tiny_skia::Transform::from_scale(factor, factor),
            &mut pixmap.as_mut(),
        );
        if geometry.title.size.w > 0 {
            let mut title_key = key.clone();
            let mut text = self.ellipsized(&title_key, geometry.title.size.w, foreground);
            if text.is_empty() && !key.title.is_ascii() {
                if let Some(family) = self.cjk_family() {
                    title_key.style = Arc::new(TitleBar {
                        font: family,
                        ..(*key.style).clone()
                    });
                    text = self.ellipsized(&title_key, geometry.title.size.w, foreground);
                }
            }
            let svg = Self::text_svg(&title_key, &text, width, foreground);
            if let Ok(tree) = usvg::Tree::from_str(&svg, self.options()) {
                let text_width = tree.root().abs_bounding_box().width();
                let x = (width as f32 - text_width) / 2.0;
                let x = x.clamp(
                    geometry.title.loc.x as f32,
                    (geometry.title.loc.x + geometry.title.size.w) as f32
                        - text_width.min(geometry.title.size.w as f32),
                );
                resvg::render(
                    &tree,
                    tiny_skia::Transform::from_scale(factor, factor)
                        .post_translate(x * factor, 0.0),
                    &mut pixmap.as_mut(),
                );
            }
        }
        for (button, rect) in geometry.buttons {
            let pixels = (rect.size.w.min(rect.size.h) - 4).max(8) * key.scale;
            let cache_key = (
                button,
                key.maximized && button == TitleBarButton::Maximize,
                pixels,
            );
            if !self.icons.contains_key(&cache_key) {
                if self.icons.len() >= 128 {
                    self.icons.clear();
                }
                let icon = load_icon(theme, button, cache_key.1, pixels, key.scale);
                self.icons.insert(cache_key, icon);
            }
            if let Some(Some((icon, symbolic))) = self.icons.get(&cache_key) {
                let mut icon = icon.clone();
                let disabled = button == TitleBarButton::Maximize && !key.can_maximize;
                if *symbolic || disabled {
                    for pixel in icon.data_mut().chunks_exact_mut(4) {
                        let alpha = u32::from(pixel[3]) * u32::from(foreground.a) / 255;
                        let alpha = if disabled { alpha / 3 } else { alpha } as u8;
                        if *symbolic {
                            pixel[0] = (u16::from(foreground.r) * u16::from(alpha) / 255) as u8;
                            pixel[1] = (u16::from(foreground.g) * u16::from(alpha) / 255) as u8;
                            pixel[2] = (u16::from(foreground.b) * u16::from(alpha) / 255) as u8;
                            pixel[3] = alpha;
                        } else {
                            for channel in pixel {
                                *channel /= 3;
                            }
                        }
                    }
                }
                let x = rect.loc.x * key.scale + (rect.size.w * key.scale - pixels) / 2;
                let y = rect.loc.y * key.scale + (rect.size.h * key.scale - pixels) / 2;
                pixmap.draw_pixmap(
                    x,
                    y,
                    icon.as_ref(),
                    &tiny_skia::PixmapPaint::default(),
                    tiny_skia::Transform::identity(),
                    None,
                );
            }
        }
        if left > 0.0 || right > 0.0 {
            let svg = format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='{width}' height='{height}'><path d='{path}' fill='white'/></svg>"
            );
            let tree = usvg::Tree::from_str(&svg, self.options()).ok()?;
            let mut mask_pixels = tiny_skia::Pixmap::new(pixmap.width(), pixmap.height())?;
            resvg::render(
                &tree,
                tiny_skia::Transform::from_scale(factor, factor),
                &mut mask_pixels.as_mut(),
            );
            pixmap.apply_mask(&tiny_skia::Mask::from_pixmap(
                mask_pixels.as_ref(),
                tiny_skia::MaskType::Alpha,
            ));
        }
        return Some(pixmap.take());
    }
}

fn load_icon(
    theme: &mut Theme,
    button: TitleBarButton,
    restored: bool,
    pixels: i32,
    scale: i32,
) -> Option<(tiny_skia::Pixmap, bool)> {
    let names = match (button, restored) {
        (TitleBarButton::Minimize, _) => ["window-minimize-symbolic", "window-minimize"],
        (TitleBarButton::Maximize, false) => ["window-maximize-symbolic", "window-maximize"],
        (TitleBarButton::Maximize, true) => ["window-restore-symbolic", "window-restore"],
        (TitleBarButton::Close, _) => ["window-close-symbolic", "window-close"],
    };
    if let Some((data, symbolic)) = theme.icon(&names, pixels, scale) {
        if let Some(icon) = decode_icon(&data, pixels) {
            return Some((icon, symbolic));
        }
        tracing::warn!(
            icon = names[0],
            "cannot decode title bar icon; using built-in control"
        );
    }
    return builtin_icon(button, restored, pixels).map(|icon| return (icon, true));
}

fn decode_icon(data: &[u8], pixels: i32) -> Option<tiny_skia::Pixmap> {
    let mut pixmap = tiny_skia::Pixmap::new(pixels as u32, pixels as u32)?;
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        // Reject huge PNG dimensions before the decoder allocates their pixels.
        let width = u32::from_be_bytes(data.get(16..20)?.try_into().ok()?);
        let height = u32::from_be_bytes(data.get(20..24)?.try_into().ok()?);
        if u64::from(width) * u64::from(height) > 4 * 1024 * 1024 {
            return None;
        }
        let image = tiny_skia::Pixmap::decode_png(data).ok()?;
        let scale =
            (pixels as f32 / image.width() as f32).min(pixels as f32 / image.height() as f32);
        let transform = tiny_skia::Transform::from_scale(scale, scale).post_translate(
            (pixels as f32 - image.width() as f32 * scale) / 2.0,
            (pixels as f32 - image.height() as f32 * scale) / 2.0,
        );
        pixmap.draw_pixmap(
            0,
            0,
            image.as_ref(),
            &tiny_skia::PixmapPaint::default(),
            transform,
            None,
        );
    } else {
        let mut options = usvg::Options::default();
        // Theme SVGs must not cause arbitrary file reads via <image href>.
        options.image_href_resolver.resolve_string = Box::new(|_, _| return None);
        let tree = usvg::Tree::from_data(data, &options).ok()?;
        let size = tree.size();
        let scale = (pixels as f32 / size.width()).min(pixels as f32 / size.height());
        let transform = tiny_skia::Transform::from_scale(scale, scale).post_translate(
            (pixels as f32 - size.width() * scale) / 2.0,
            (pixels as f32 - size.height() * scale) / 2.0,
        );
        resvg::render(&tree, transform, &mut pixmap.as_mut());
    }
    return Some(pixmap);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_rasterize_at_output_scale() {
        let mut theme = Theme::new("poly-nonexistent-test-theme".to_owned());
        for button in [
            TitleBarButton::Minimize,
            TitleBarButton::Maximize,
            TitleBarButton::Close,
        ] {
            let (icon, _) = load_icon(&mut theme, button, false, 32, 2).unwrap();
            assert_eq!(icon.width(), 32);
            assert!(icon.pixels().iter().any(|pixel| return pixel.alpha() > 0));
        }
        assert!(decode_icon(b"not an image", 16).is_none());
        assert_eq!(xml("<title & 'a'>"), "&lt;title &amp; &apos;a&apos;&gt;");
    }

    fn key() -> Key {
        return Key {
            width: 180,
            height: 28,
            scale: 2,
            title: Arc::from(""),
            style: Arc::new(TitleBar::default()),
            focused: true,
            maximized: false,
            can_maximize: true,
            hover: None,
            pressed: None,
            radii: [1200, 1200],
        };
    }

    fn title_pixels(key: &Key, pixels: &[u8]) -> usize {
        let geometry = BarGeometry::new(key.width, key.height, &key.style);
        let mut count = 0;
        for y in 0..key.height * key.scale {
            for x in geometry.title.loc.x * key.scale
                ..(geometry.title.loc.x + geometry.title.size.w) * key.scale
            {
                let index = ((y * key.width * key.scale + x) * 4) as usize;
                let pixel = &pixels[index..index + 4];
                if pixel[3] > 0
                    && pixel[..3]
                        != [
                            key.style.background.r,
                            key.style.background.g,
                            key.style.background.b,
                        ]
                {
                    count += 1;
                }
            }
        }
        return count;
    }

    fn cache(capacity: usize) -> (Cache, mpsc::Receiver<Work>) {
        let (sender, receiver) = mpsc::sync_channel(capacity);
        return (
            Cache {
                sender,
                slots: HashMap::new(),
                pending: HashSet::new(),
                generation: 0,
                bytes: 0,
                alive: HashSet::from([1, 2, 3]),
                hover: None,
                press: None,
                last_click: None,
            },
            receiver,
        );
    }

    fn take_request(receiver: &mpsc::Receiver<Work>) -> Request {
        return match receiver.try_recv().unwrap() {
            Work::Rasterize(request) => request,
            Work::Fonts(_) => panic!("test cache does not enqueue font scans"),
        };
    }

    #[test]
    fn first_frame_has_background_controls_and_rounded_corners_without_a_worker() {
        let mut key = key();
        let pixels = placeholder(&key).unwrap();
        assert_eq!(pixels.len(), pixel_bytes(&key));
        assert_eq!(pixels[3], 0);
        assert_eq!(pixels[((key.width * key.scale - 1) * 4 + 3) as usize], 0);
        let background = key.style.background;
        let foreground = key.style.text;
        assert!(pixels.chunks_exact(4).any(|pixel| {
            return pixel == [background.r, background.g, background.b, background.a];
        }));
        assert!(pixels.chunks_exact(4).any(|pixel| {
            return pixel == [foreground.r, foreground.g, foreground.b, foreground.a];
        }));
        let (mut cache, receiver) = cache(1);
        let first = cache.buffer(1, key.clone()).unwrap();
        assert_eq!(first.size, (key.width, key.height).into());
        assert_eq!(cache.bytes, pixel_bytes(&key));
        key.width += 80;
        assert_eq!(cache.buffer(1, key).unwrap().size, first.size);
        assert_eq!(take_request(&receiver).key.width, first.size.w);
        assert!(receiver.try_recv().is_err());
        assert_eq!(cache.pending.len(), 1);
    }

    #[test]
    fn resizing_keeps_the_actual_source_size_and_accounts_for_saved_pixels() {
        let (mut cache, receiver) = cache(1);
        let old = key();
        cache.buffer(1, old.clone()).unwrap();
        let request = take_request(&receiver);
        cache.accept(Reply::Ready(request, placeholder(&old)));
        let mut resized = old.clone();
        resized.width *= 3;
        resized.height += 12;
        let fallback = cache.buffer(1, resized.clone()).unwrap();
        assert_eq!(fallback.size, (old.width, old.height).into());
        let plate_bytes = (25 * resized.height * resized.scale * resized.scale * 4) as usize;
        assert_eq!(cache.bytes, pixel_bytes(&old) + plate_bytes);
        cache.prune(&HashSet::from([1]));
        assert_eq!(cache.bytes, pixel_bytes(&old) + plate_bytes);
        let request = take_request(&receiver);
        let mut newest = resized.clone();
        newest.width += 80;
        assert_eq!(cache.buffer(1, newest.clone()).unwrap().size, fallback.size);
        assert_eq!(cache.bytes, pixel_bytes(&old) + plate_bytes);
        cache.accept(Reply::Ready(request, placeholder(&resized)));
        let intermediate = cache.buffer(1, newest.clone()).unwrap();
        assert_eq!(intermediate.size, (resized.width, resized.height).into());
        assert_eq!(cache.bytes, pixel_bytes(&resized) + plate_bytes);
        let request = take_request(&receiver);
        assert_eq!(request.key, newest);
        cache.accept(Reply::Ready(request, placeholder(&newest)));
        assert_eq!(
            cache.buffer(1, newest.clone()).unwrap().size,
            (newest.width, newest.height).into()
        );
        assert_eq!(cache.bytes, pixel_bytes(&newest));
        assert!(cache.pending.is_empty());
    }

    #[test]
    fn resize_fallback_keeps_title_and_controls_at_native_size() {
        let old = key();
        let pixels = placeholder(&old).unwrap();
        let raster = Raster::new(&old, &pixels);
        let mut resized = old.clone();
        resized.width = old.width * 3;
        assert!(raster.background_for_resize(&resized, MAX_CACHE_BYTES));
        let parts = raster.parts(&resized);

        assert!(parts.iter().all(|part| {
            return part.source.size.w <= part.destination.size.w
                && part.source.size.h == part.destination.size.h;
        }));
        assert!(parts.iter().any(|part| {
            return part.source.size.w == 1 && part.destination.size.w > 1;
        }));
        assert!(parts.len() >= 3);

        let covered: i64 = parts
            .iter()
            .map(|part| return i64::from(part.destination.size.w * part.destination.size.h))
            .sum();
        assert_eq!(covered, i64::from(resized.width * resized.height));
        for (index, part) in parts.iter().enumerate() {
            for other in &parts[index + 1..] {
                assert!(part.destination.intersection(other.destination).is_none());
            }
        }
    }

    #[test]
    fn narrow_resize_plates_track_the_effective_corner_radius() {
        let old = key();
        let raster = Raster::new(&old, &placeholder(&old).unwrap());
        let mut narrow = old.clone();
        narrow.width = 23;
        assert!(raster.background_for_resize(&narrow, MAX_CACHE_BYTES));
        assert_eq!(
            raster.cached_resize_background(&narrow).unwrap().left_width,
            11
        );

        let mut wider = narrow.clone();
        wider.width = 25;
        assert!(raster.background_for_resize(&wider, MAX_CACHE_BYTES));
        assert_eq!(
            raster.cached_resize_background(&wider).unwrap().left_width,
            12
        );
    }

    #[test]
    fn full_or_disconnected_workers_do_not_leave_a_new_frame_blank() {
        let (mut cache, receiver) = cache(1);
        assert!(cache.buffer(1, key()).is_some());
        assert!(cache.buffer(2, key()).is_some());
        assert!(!cache.pending.contains(&(2, key().scale)));
        drop(receiver);
        assert!(cache.buffer(3, key()).is_some());
        assert!(!cache.pending.contains(&(3, key().scale)));
    }

    #[test]
    fn raster_bounds_corners_and_button_feedback() {
        let mut theme = Theme::new("poly-nonexistent-test-theme".to_owned());
        let mut rasterizer = Rasterizer::default();
        let mut key = key();
        let normal = rasterizer.draw(&key, &mut theme).unwrap();
        assert_eq!(normal.len(), pixel_bytes(&key));
        assert_eq!(normal[3], 0);
        assert_eq!(normal[((key.width * key.scale - 1) * 4 + 3) as usize], 0);
        key.hover = Some(TitleBarButton::Close);
        let hover = rasterizer.draw(&key, &mut theme).unwrap();
        assert_ne!(hover, normal);
        key.pressed = key.hover;
        assert_ne!(rasterizer.draw(&key, &mut theme).unwrap(), hover);
        key.width = i32::MAX;
        assert!(rasterizer.draw(&key, &mut theme).is_none());
        assert!(placeholder(&key).is_none());
        key.width = 180;
        key.scale = 0;
        assert!(rasterizer.draw(&key, &mut theme).is_none());
        assert!(placeholder(&key).is_none());
    }

    #[test]
    fn first_nonempty_title_rasterizes_before_system_font_scan() {
        let mut theme = Theme::new("poly-nonexistent-test-theme".to_owned());
        let mut rasterizer = Rasterizer::default();
        let mut key = key();
        key.title = Arc::from("Qt title appears immediately");
        key.style = Arc::new(TitleBar {
            font: "A configured font not present in the fast fallback".to_owned(),
            ..TitleBar::default()
        });
        let pixels = rasterizer.draw_initial(&key, &mut theme).unwrap();
        if rasterizer.options().fontdb.faces().next().is_some() {
            assert!(title_pixels(&key, &pixels) > 0);
        }
        assert!(!rasterizer.system_fonts_loaded);

        let mut cjk_key = key.clone();
        cjk_key.title = Arc::from("第二窗口 标题");
        let pixels = rasterizer.draw_initial(&cjk_key, &mut theme).unwrap();
        if rasterizer.cjk_fonts_loaded {
            assert!(title_pixels(&cjk_key, &pixels) > 0);

            let mut configured_font = cjk_key.clone();
            configured_font.style = Arc::new(TitleBar {
                font: "DejaVu Sans".to_owned(),
                ..(*cjk_key.style).clone()
            });
            let configured_pixels = rasterizer.draw(&configured_font, &mut theme).unwrap();
            assert_eq!(configured_pixels, pixels);
        }

        rasterizer.load_system_fonts();
        let mut system_font_key = key.clone();
        system_font_key.style = Arc::new(TitleBar {
            font: "sans-serif".to_owned(),
            ..(*key.style).clone()
        });
        let pixels = rasterizer.draw(&system_font_key, &mut theme).unwrap();
        if rasterizer.options().fontdb.faces().next().is_some() {
            assert!(title_pixels(&system_font_key, &pixels) > 0);
        }
    }

    #[test]
    fn stale_and_closed_window_replies_do_not_restore_cached_pixels() {
        let (mut cache, receiver) = cache(32);
        let old = key();
        let first = cache.buffer(1, old.clone()).unwrap();
        let request = take_request(&receiver);
        cache.accept(Reply::Ready(request, placeholder(&old)));
        let mut key = old.clone();
        key.width += 80;
        assert_eq!(cache.buffer(1, key.clone()).unwrap().size, first.size);
        let request = take_request(&receiver);
        cache.invalidate();
        cache.accept(Reply::Ready(request, placeholder(&key)));
        let plate_bytes = (25 * key.height * key.scale * key.scale * 4) as usize;
        assert_eq!(cache.bytes, pixel_bytes(&old) + plate_bytes);
        assert_eq!(cache.buffer(1, key.clone()).unwrap().size, first.size);
        let request = take_request(&receiver);
        cache.prune(&HashSet::new());
        cache.accept(Reply::Ready(request, placeholder(&key)));
        assert_eq!(cache.bytes, 0);
        assert!(cache.pending.is_empty());
        assert!(cache.slots.is_empty());
    }

    #[test]
    fn simultaneous_raster_replies_respect_the_cache_budget() {
        let (mut cache, receiver) = cache(32);
        for id in 1..=3 {
            assert!(cache.buffer(id, key()).is_some());
            let request = take_request(&receiver);
            cache.accept(Reply::Ready(request, placeholder(&key())));
        }
        let mut key = key();
        key.width = 8192;
        key.height = 128;
        for id in 1..=3 {
            assert!(cache.buffer(id, key.clone()).is_some());
        }
        for _ in 1..=3 {
            let request = take_request(&receiver);
            cache.accept(Reply::Ready(request, Some(vec![0; pixel_bytes(&key)])));
            assert!(cache.bytes <= MAX_CACHE_BYTES);
        }
        assert_eq!(cache.bytes, pixel_bytes(&key));
        assert_eq!(cache.slots.len(), 1);
        assert!(cache.slots[&(2, key.scale)].buffer.is_some());
        assert!(cache.pending.is_empty());
        assert!(cache.buffer(1, key).is_some());
        assert_eq!(take_request(&receiver).slot.0, 1);
    }

    #[test]
    fn capped_titles_keep_the_first_512_characters() {
        let short: Arc<str> = Arc::from("kitty");
        let capped = crate::core::render::capped_title(&short);
        assert!(Arc::ptr_eq(&short, &capped));
        assert_eq!(&*capped, "kitty");

        // Multi-byte characters count as characters, not bytes, exactly like
        // the `.chars().take(512)` this replaced.
        let long: Arc<str> = Arc::from("é".repeat(600));
        let capped = crate::core::render::capped_title(&long);
        assert_eq!(capped.chars().count(), 512);
        assert_eq!(&*capped, &"é".repeat(512));

        let ascii: Arc<str> = Arc::from("x".repeat(513));
        assert_eq!(
            &*crate::core::render::capped_title(&ascii),
            &"x".repeat(512)
        );
    }

    #[test]
    fn title_bar_identity_is_compared_by_content() {
        let title: Arc<str> = Arc::from("kitty");
        let style = Arc::new(TitleBar::default());
        let one = crate::core::render::TitleBarKey {
            title: Arc::clone(&title),
            style: Arc::clone(&style),
        };
        let same = crate::core::render::TitleBarKey {
            title: Arc::clone(&title),
            style: Arc::clone(&style),
        };
        assert_eq!(one, same);
        let other_title = crate::core::render::TitleBarKey {
            title: Arc::from("kitty"),
            style: Arc::clone(&style),
        };
        assert_ne!(one, other_title);
        let other_style = crate::core::render::TitleBarKey {
            title: Arc::clone(&title),
            style: Arc::new(TitleBar {
                height: 40,
                ..TitleBar::default()
            }),
        };
        assert_ne!(one, other_style);
    }
}
