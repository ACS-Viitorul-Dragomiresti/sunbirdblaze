//! Per-element glass geometry and the Linux Wayland surface bridge.
//!
//! Geometry is collected while GPUI paints the active scene, then consumed
//! once the renderer presents that scene. The Wayland popup backend uses the
//! panel rectangles plus child-content cut-outs so text and controls remain
//! sharp above KWin's blur region.

use std::{
   cell::RefCell,
   ffi::c_void,
   sync::atomic::{
      AtomicBool,
      AtomicPtr,
      Ordering,
   },
};

use crate::os::DesktopOs;

/// One rectangle in GPUI's scaled-pixel coordinate space.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
   pub x:      f32,
   pub y:      f32,
   pub width:  f32,
   pub height: f32,
}

impl Rect {
   fn finite(self) -> bool {
      [self.x, self.y, self.width, self.height]
         .into_iter()
         .all(f32::is_finite)
         && self.width > 0.0
         && self.height > 0.0
   }

   pub(super) fn right(self) -> f32 {
      self.x + self.width
   }

   pub(super) fn bottom(self) -> f32 {
      self.y + self.height
   }

   fn contains(self, other: Self) -> bool {
      other.x >= self.x
         && other.y >= self.y
         && other.right() <= self.right()
         && other.bottom() <= self.bottom()
   }
}

/// A glass panel found in the current GPUI scene.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Panel {
   pub window:      usize,
   /// Paint order of the panel background; later child elements stay sharp.
   pub order:       u64,
   /// Stable identity derived from the selector that supplied backdrop-filter.
   pub identity:    u64,
   pub bounds:      Rect,
   /// GPUI order: top-left, top-right, bottom-right, bottom-left.
   pub radii:       [f32; 4],
   pub blur_radius: f32,
   /// HSLA, premultiplied only when rasterized into the Wayland buffer.
   pub tint:        [f32; 4],
}

/// Geometry needed to present one frame of the glass overlay.
#[derive(Default)]
pub struct Frame {
   pub panels:     Vec<Panel>,
   /// (window, paint order, bounds) for foreground-capable primitives.
   pub foreground: Vec<(usize, u64, Rect)>,
   next_order:     u64,
}

thread_local! {
   static FRAME: RefCell<Frame> = RefCell::new(Frame::default());
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
static OVERLAY_READY: AtomicBool = AtomicBool::new(false);
thread_local! {
   static READY_PANELS: RefCell<Vec<Panel>> = const { RefCell::new(Vec::new()) };
}
static WARNED_NO_PARENT: AtomicBool = AtomicBool::new(false);
static PARENT_XDG_SURFACE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static PARENT_WL_SURFACE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// Whether the active theme contains a per-element blur declaration.
pub fn active() -> bool {
   ACTIVE.load(Ordering::Acquire)
}

/// True only when the KWin popup for this exact panel geometry is ready.
pub fn overlay_ready_for(window: usize, identity: u64, bounds: [f32; 4]) -> bool {
   READY_PANELS.with_borrow(|panels| {
      panels.iter().any(|panel| {
         panel.window == window
            && panel.identity == identity
            && (panel.bounds.x - bounds[0]).abs() < 0.5
            && (panel.bounds.y - bounds[1]).abs() < 0.5
            && (panel.bounds.width - bounds[2]).abs() < 0.5
            && (panel.bounds.height - bounds[3]).abs() < 0.5
      })
   })
}

/// Called by the theme flush when the current sheet changes.
pub fn set_active(active: bool) {
   ACTIVE.store(active, Ordering::Release);
   if !active {
      OVERLAY_READY.store(false, Ordering::Release);
      clear_frame();
   }
}

/// Remembers the first xdg_surface created by GPUI. On Wayland this is the
/// main Discord window; later xdg_surfaces are generally popups.
pub fn note_xdg_surface(proxy: *mut c_void) {
   if proxy.is_null() {
      return;
   }
   let _ = PARENT_XDG_SURFACE.compare_exchange(
      std::ptr::null_mut(),
      proxy,
      Ordering::AcqRel,
      Ordering::Acquire,
   );
}

/// Remembers the first Wayland surface, which belongs to the main GPUI window.
pub fn note_surface(proxy: *mut c_void) {
   if proxy.is_null() {
      return;
   }
   let _ = PARENT_WL_SURFACE.compare_exchange(
      std::ptr::null_mut(),
      proxy,
      Ordering::AcqRel,
      Ordering::Acquire,
   );
}

/// Returns the captured main wl_surface, or null until GPUI creates it.
pub fn parent_surface() -> *mut c_void {
   PARENT_WL_SURFACE.load(Ordering::Acquire)
}

/// Returns the captured main xdg_surface, or null until GPUI creates it.
pub fn parent_xdg_surface() -> *mut c_void {
   PARENT_XDG_SURFACE.load(Ordering::Acquire)
}

/// Capture the bounds of a child quad. Its fill will be exposed above the
/// glass popup instead of being softened with the material behind it.
pub fn capture_quad(window: usize, bounds: [f32; 4]) {
   if !active() {
      return;
   }
   let rect = Rect {
      x:      bounds[0],
      y:      bounds[1],
      width:  bounds[2],
      height: bounds[3],
   };
   if rect.finite() {
      FRAME.with_borrow_mut(|frame| {
         let order = frame.next_order;
         frame.next_order = frame.next_order.wrapping_add(1);
         frame.foreground.push((window, order, rect));
      });
   }
}

/// Capture an image or SVG element. GPUI supplies its bounds as four floats.
pub fn capture_image(window: usize, bounds: [f32; 4]) {
   capture_quad(window, bounds);
}

/// Capture one glyph using a conservative cell around its origin. Adjacent
/// cells are merged before being sent as Wayland region subtractions.
pub fn capture_glyph(window: usize, x: f32, y: f32, size: f32) {
   if !active() || !x.is_finite() || !y.is_finite() || !size.is_finite() || size <= 0.0 {
      return;
   }
   // The GPUI glyph painter provides the baseline origin and font size, not
   // the glyph advance. A slightly generous cell protects descenders and
   // italic overhangs without cutting large gaps through the material.
   let rect = Rect {
      x:      x - size * 0.10,
      y:      y - size * 0.95,
      width:  size * 1.15,
      height: size * 1.25,
   };
   FRAME.with_borrow_mut(|frame| {
      let order = frame.next_order;
      frame.next_order = frame.next_order.wrapping_add(1);
      frame.foreground.push((window, order, rect));
   });
}

/// Capture a Box whose rule contains backdrop-filter. The normal GPUI quad is
/// made transparent; the popup backend paints the tinted glass surface.
pub fn capture_panel(
   window: usize,
   identity: u64,
   bounds: [f32; 4],
   radii: [f32; 4],
   blur_radius: f32,
   tint: [f32; 4],
) {
   if !active() || !blur_radius.is_finite() || blur_radius <= 0.0 {
      return;
   }
   let rect = Rect {
      x:      bounds[0],
      y:      bounds[1],
      width:  bounds[2],
      height: bounds[3],
   };
   if !rect.finite() || !radii.into_iter().all(f32::is_finite) {
      return;
   }
   FRAME.with_borrow_mut(|frame| {
      let order = frame.next_order;
      frame.next_order = frame.next_order.wrapping_add(1);
      frame.panels.push(Panel {
         window,
         order,
         identity,
         bounds: rect,
         radii,
         blur_radius: blur_radius.clamp(0.0, 64.0),
         tint,
      });
   });
}

/// Move this frame's geometry to the compositor backend. Called after the
/// main WGPU draw so the parent surface's new pixels are committed first.
pub fn take_frame() -> Frame {
   FRAME.with_borrow_mut(std::mem::take)
}

/// Flushes the scene geometry after GPUI's draw. The native KWin surface
/// backend is initialized lazily once the main xdg_surface is available.
pub fn present_frame() {
   let frame = take_frame();
   if !active() && frame.panels.is_empty() {
      OVERLAY_READY.store(false, Ordering::Release);
      READY_PANELS.with_borrow_mut(Vec::clear);
      let _ = super::glass_wayland_native::present(frame);
      return;
   }
   if !parent_xdg_surface().is_null() {
      WARNED_NO_PARENT.store(false, Ordering::Release);
      let panels = frame.panels.clone();
      let was_ready = OVERLAY_READY.load(Ordering::Acquire);
      let previous = READY_PANELS.with_borrow(Clone::clone);
      let ready_panels = super::glass_wayland_native::present(frame);
      let ready = !panels.is_empty() && ready_panels.len() == panels.len();
      let changed = previous != ready_panels;
      READY_PANELS.with_borrow_mut(|current| *current = ready_panels);
      OVERLAY_READY.store(ready, Ordering::Release);
      // Repaint when any individual panel becomes ready or loses readiness.
      // One pending popup must not keep already-ready panels opaque.
      if ready != was_ready || changed {
         crate::os::Os::force_redraw(None);
      }
      return;
   }
   OVERLAY_READY.store(false, Ordering::Release);
   READY_PANELS.with_borrow_mut(Vec::clear);
   if !WARNED_NO_PARENT.swap(true, Ordering::Relaxed) {
      log::warn!(
         "liquid glass: no main Wayland xdg_surface was observed; per-element blur is unavailable"
      );
   }
}

/// Discard geometry when the active theme stops using backdrop-filter.
pub fn clear_frame() {
   FRAME.with_borrow_mut(|frame| *frame = Frame::default());
}

/// Foreground cut-outs wholly contained by a panel. Parent background quads
/// that exactly match the panel itself are excluded.
pub fn cutouts(frame: &Frame, panel: Panel) -> Vec<Rect> {
   let mut rects = frame
      .foreground
      .iter()
      .filter_map(|(window, order, rect)| {
         (*window == panel.window
            && *order > panel.order
            && panel.bounds.contains(*rect)
            && !same_rect(*rect, panel.bounds))
         .then_some(*rect)
      })
      .collect::<Vec<_>>();
   rects.sort_by(|a, b| {
      a.y.total_cmp(&b.y)
         .then_with(|| a.x.total_cmp(&b.x))
         .then_with(|| a.width.total_cmp(&b.width))
   });

   let mut merged: Vec<Rect> = Vec::with_capacity(rects.len());
   for rect in rects {
      if let Some(last) = merged.last_mut()
         && (rect.y <= last.bottom() + 1.0)
         && (rect.x <= last.right() + 1.5)
         && (rect.right() >= last.x - 1.5)
      {
         let right = last.right().max(rect.right());
         let bottom = last.bottom().max(rect.bottom());
         last.x = last.x.min(rect.x);
         last.y = last.y.min(rect.y);
         last.width = right - last.x;
         last.height = bottom - last.y;
      } else {
         merged.push(rect);
      }
   }
   merged
}

fn same_rect(a: Rect, b: Rect) -> bool {
   (a.x - b.x).abs() < 0.25
      && (a.y - b.y).abs() < 0.25
      && (a.width - b.width).abs() < 0.25
      && (a.height - b.height).abs() < 0.25
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn cutouts_merge_text_cells_and_ignore_other_windows() {
      let panel = Panel {
         window:      10,
         order:       2,
         identity:    1,
         bounds:      Rect {
            x:      10.0,
            y:      10.0,
            width:  200.0,
            height: 100.0,
         },
         radii:       [18.0; 4],
         blur_radius: 18.0,
         tint:        [0.67, 0.2, 0.15, 0.15],
      };
      let frame = Frame {
         panels: vec![panel],
         foreground: vec![
            (10, 3, Rect {
               x:      20.0,
               y:      30.0,
               width:  8.0,
               height: 12.0,
            }),
            (10, 4, Rect {
               x:      29.0,
               y:      30.0,
               width:  8.0,
               height: 12.0,
            }),
            (11, 5, Rect {
               x:      40.0,
               y:      30.0,
               width:  8.0,
               height: 12.0,
            }),
            (10, 6, panel.bounds),
            (10, 1, Rect {
               x:      40.0,
               y:      30.0,
               width:  8.0,
               height: 12.0,
            }),
            (10, 7, Rect {
               x:      250.0,
               y:      30.0,
               width:  8.0,
               height: 12.0,
            }),
         ],
         ..Frame::default()
      };
      let cutouts = cutouts(&frame, panel);
      assert_eq!(cutouts.len(), 1);
      assert_eq!(cutouts[0], Rect {
         x:      20.0,
         y:      30.0,
         width:  17.0,
         height: 12.0,
      });
   }

   #[test]
   fn rejects_non_finite_and_empty_geometry() {
      assert!(
         !Rect {
            x:      f32::NAN,
            y:      0.0,
            width:  1.0,
            height: 1.0,
         }
         .finite()
      );
      assert!(
         !Rect {
            x:      0.0,
            y:      0.0,
            width:  0.0,
            height: 1.0,
         }
         .finite()
      );
   }
}
