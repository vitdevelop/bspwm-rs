#![cfg_attr(not(feature = "real"), allow(dead_code))]
//! The mouse cursor as render elements.
//!
//! A DRM/KMS backend owns the whole screen, so nothing draws the pointer
//! for it (the nested winit backend's host compositor does): this module
//! builds the cursor's render elements — either the named default cursor
//! from the user's xcursor theme, or the surface a client set through
//! `wl_pointer.set_cursor` — for `crate::render::output_elements` to put
//! on top of everything else. Modeled on Smithay's reference compositor
//! anvil's `drawing.rs` `PointerElement`/`cursor.rs`, minus cursor
//! animation (the first frame of the theme's cursor is used).

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement};
use smithay::backend::renderer::element::surface::{render_elements_from_surface_tree, WaylandSurfaceRenderElement};
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::{ImportAll, ImportMem, Renderer, Texture};
use std::collections::HashMap;

use smithay::input::pointer::{CursorIcon, CursorImageStatus, CursorImageSurfaceData};
use smithay::utils::{Logical, Point, Scale, Transform};
use smithay::wayland::compositor::with_states;

/// Preferred cursor size in pixels when `XCURSOR_SIZE` is unset.
const DEFAULT_SIZE: u32 = 24;

smithay::backend::renderer::element::render_elements! {
    /// One cursor render element: the theme's named cursor, or a client's cursor surface.
    pub CursorElement<R> where R: ImportAll + ImportMem;
    Named = MemoryRenderBufferRenderElement<R>,
    Surface = WaylandSurfaceRenderElement<R>,
}

/// One decoded cursor image and where its hot spot is.
struct Entry {
    buffer: MemoryRenderBuffer,
    hotspot: Point<i32, Logical>,
}

/// The xcursor theme's cursors, decoded on first use and cached per
/// `CursorIcon` (`wp_cursor_shape` and `wl_pointer.set_cursor` both end up
/// asking for a named cursor).
pub struct CursorImages {
    theme: xcursor::CursorTheme,
    theme_name: String,
    size: u32,
    cache: HashMap<CursorIcon, Entry>,
    /// The plain default arrow (or a square if the theme has none), used
    /// for any name the theme lacks.
    fallback: Entry,
}

fn load_entry(theme: &xcursor::CursorTheme, names: &[&str], size: u32) -> Option<Entry> {
    names.iter().find_map(|name| {
        let path = theme.load_icon(name)?;
        let data = std::fs::read(path).ok()?;
        let images = xcursor::parser::parse_xcursor(&data)?;
        let image = images
            .into_iter()
            .min_by_key(|i| (i.size as i64 - size as i64).abs())?;
        Some(Entry {
            buffer: MemoryRenderBuffer::from_slice(
                &image.pixels_rgba,
                Fourcc::Abgr8888,
                (image.width as i32, image.height as i32),
                1,
                Transform::Normal,
                None,
            ),
            hotspot: (image.xhot as i32, image.yhot as i32).into(),
        })
    })
}

impl CursorImages {
    /// Opens the xcursor theme named by `XCURSOR_THEME` (else `default`)
    /// at `XCURSOR_SIZE` (else 24) and decodes its default arrow. Without
    /// that theme it takes Adwaita: some systems (Alpine) install it but name
    /// no default. Falls back to a small solid square if there is neither, so
    /// the pointer is always visible.
    pub fn load() -> Self {
        let mut theme_name = std::env::var("XCURSOR_THEME").unwrap_or_else(|_| "default".into());
        let size = std::env::var("XCURSOR_SIZE")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(DEFAULT_SIZE);
        const ARROW: [&str; 3] = ["default", "left_ptr", "arrow"];
        let mut theme = xcursor::CursorTheme::load(&theme_name);
        let mut arrow = load_entry(&theme, &ARROW, size);
        if arrow.is_none() {
            let adwaita = xcursor::CursorTheme::load("Adwaita");
            arrow = load_entry(&adwaita, &ARROW, size);
            if arrow.is_some() {
                (theme, theme_name) = (adwaita, "Adwaita".into());
            }
        }
        let fallback = match arrow {
            Some(entry) => {
                tracing::info!(theme = theme_name, size, "loaded the default cursor");
                entry
            }
            None => {
                tracing::warn!(theme = theme_name, "no xcursor theme found; using a plain square cursor");
                Entry {
                    buffer: MemoryRenderBuffer::from_slice(
                        &[0xFFu8; 12 * 12 * 4],
                        Fourcc::Abgr8888,
                        (12, 12),
                        1,
                        Transform::Normal,
                        None,
                    ),
                    hotspot: (0, 0).into(),
                }
            }
        };
        Self {
            theme,
            theme_name,
            size,
            cache: HashMap::new(),
            fallback,
        }
    }

    /// The image for `icon`: the theme's cursor of that name (or one of
    /// the icon's legacy alternative names), else the default arrow.
    fn entry(&mut self, icon: CursorIcon) -> &Entry {
        if !self.cache.contains_key(&icon) {
            let mut names = vec![icon.name()];
            names.extend_from_slice(icon.alt_names());
            match load_entry(&self.theme, &names, self.size) {
                Some(entry) => {
                    self.cache.insert(icon, entry);
                }
                None => {
                    tracing::debug!(theme = self.theme_name, icon = icon.name(), "theme has no such cursor; using the default arrow");
                    return &self.fallback;
                }
            }
        }
        self.cache.get(&icon).unwrap_or(&self.fallback)
    }
}

/// The cursor's render elements for one output. `location` is the
/// pointer position in that output's own logical coordinates.
pub fn cursor_elements<R>(
    renderer: &mut R,
    images: &mut CursorImages,
    status: &CursorImageStatus,
    location: Point<f64, Logical>,
    scale: Scale<f64>,
) -> Vec<CursorElement<R>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Texture + Clone + Send + 'static,
{
    match status {
        CursorImageStatus::Hidden => Vec::new(),
        CursorImageStatus::Named(icon) => {
            let entry = images.entry(*icon);
            let at = (location - entry.hotspot.to_f64()).to_physical(scale);
            match MemoryRenderBufferRenderElement::from_buffer(renderer, at, &entry.buffer, None, None, None, Kind::Cursor) {
                Ok(element) => vec![CursorElement::Named(element)],
                Err(err) => {
                    tracing::warn!("failed to import the cursor: {err}");
                    Vec::new()
                }
            }
        }
        CursorImageStatus::Surface(surface) => {
            let hotspot = with_states(surface, |states| {
                states
                    .data_map
                    .get::<CursorImageSurfaceData>()
                    .and_then(|data| data.lock().ok().map(|d| d.hotspot))
                    .unwrap_or_default()
            });
            let at = (location - hotspot.to_f64()).to_physical(scale).to_i32_round();
            render_elements_from_surface_tree(renderer, surface, at, scale, 1.0, Kind::Cursor)
        }
    }
}
