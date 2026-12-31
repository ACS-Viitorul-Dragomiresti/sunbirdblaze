# Liquid Glass references and implementation notes

These are research references, not source files to drop into Sunbird. Their CSS selectors target Discord's browser DOM and cannot be used unchanged by Sunbird's native GPUI element tree.

## Findings

### Translucence — CapnKitten

Useful ideas:
- Keep blur radius, saturation, background opacity, shadow, radius, and light angle as independent material parameters.
- The `liquidGlass` mixin composes backdrop blur/saturation with an inset multi-layer reflection shadow.
- The `--lx` / `--ly` light-angle terms make the rim/reflections directional rather than a uniform outline.
- Its card/input helpers distinguish material treatment from global app background treatment.

Do not port the wallpaper fallback as live blur: the fallback uses a fixed background image, so it cannot refract live chat content. Keep the requested no-wallpaper appearance.

### Futuristic — TheRealMagyar

Useful ideas:
- Split user-editable theme settings (the small entry theme) from the large component-style engine.
- Define a compact, consistent surface token system: normal glass, strong glass, soft glass, popout fill, border, hover border, highlight, radii, and easing.
- Treat menus/popouts/notifications as separate surface classes; some of them intentionally use a solid fill and explicitly disable backdrop filtering. That is a useful performance and legibility lesson.
- Motion should prefer transform/opacity and avoid expensive per-row filters.

Do not copy the Vencord/BBD selectors or Vencord plugin blocks.

### Glasscord — NMWplays

Useful ideas:
- Per-surface styling inventory: server rail, sidebars, chat content, member panel, composer, user popouts, menus and tooltips.
- Uses a compact control vocabulary for blur and brightness, and rounded glass panels.
- Has a useful distinction between surfaces that need backdrop blur and surfaces where simpler translucent fills are enough.

Do not copy its DOM class names; they are tied to Discord's web UI and are not GPUI identifiers. Its global background image is not part of this design.

## Proposed Mocha material tokens

| Token | Initial value | Purpose |
| --- | ---: | --- |
| Glass fill | `#1e1e2e` at 0.15 alpha | Neutral Mocha base |
| Blur | 18 px | Default material softness |
| Saturation | 165% | Keep backdrop colors alive |
| Contrast | 108% | Small separation boost |
| Radius | 18–26 px by surface | Avoid one radius everywhere |
| Rim | Directional, low-opacity | Meniscus / thickness cue |
| Sheen | Top-left directional reflection | Specular light |
| Shadow | Soft and layered | Depth without neon glow |
| Accent | `#cba6f7` | Sparse mauve reflection |
| Secondary glint | `#b4befe` / `#89b4fa` | Sparse cool reflection |

These are initial playground settings, not measured final values for native rendering.

## Native implementation boundary

A browser's `backdrop-filter` automatically samples the composited pixels behind an element. A native GPUI implementation must explicitly reproduce that behaviour:

1. Identify glass panel rectangles and their z-order in the scene.
2. Capture or copy the already-rendered scene region beneath each glass panel, excluding the panel itself.
3. Blur/downsample that region (a separable multi-pass Gaussian or Kawase blur is a practical first implementation).
4. Composite the blurred region clipped to the panel shape, then apply tint, directional rim and sheen.
5. Preserve crisp foreground panel content by drawing it after the blurred surface.
6. Re-capture when content scrolls/animates and manage resize, multiple overlapping panels, HiDPI scale, popouts and window occlusion.

A Vulkan layer that draws one background shader before GPUI's main pass is not equivalent to this. It can provide a render hook and GPU resource patterns, but a per-panel effect requires a copy/capture point in the actual scene's render order. KWin's window blur is also not a substitute: it blurs content behind the top-level window, not Discord UI behind an in-window panel.

## Test strategy

- Browser lab: validate the visual language and tune token values.
- Rust unit tests: parser bounds, accepted selector targets, rule propagation, and render-hook activation.
- Native integration: a Phoenix development build must show a moving chat/message backdrop blurred *inside* the glass panel while the panel's own text and icons remain sharp.
- Regression tests: overlapping popouts, resizing and display scale changes, scrolling/animated messages, multiple panels, and zero/unsupported blur fallbacks.

A green browser test or parser-only Rust test is not a native per-element blur acceptance test.

## A promising first native implementation on KDE Wayland

A KWin-specific route may be simpler than inserting blur passes into GPUI's WGPU renderer. KWin's blur effect supports a blur region attached to a Wayland surface. A separate `xdg_popup` is a separate compositor surface stacked above its parent window, so a transparent popup overlay can request blur behind only selected rectangles. The main Discord surface itself is not suitable: its blur region affects the desktop behind the top-level window, not the app's own pixels.

Proposed proof of concept:

1. Observe the main app's `wl_surface` and its matching `xdg_surface` before GPUI creates its Wayland/Vulkan window. The existing Linux hook code already installs early libwayland hooks; a hook of `wl_proxy_marshal_array_flags` can record `xdg_wm_base.get_xdg_surface`, while the `vkCreateWaylandSurfaceKHR` call identifies the `wl_surface` actually presented by GPUI.
2. Create one transparent, input-empty `xdg_popup` sized to the parent window and positioned at its origin. Keep its Wayland event handling on a dedicated queue so it does not interfere with GPUI's queue.
3. Attach an ARGB shared-memory buffer that is transparent outside glass panels and draws the Mocha tint, directional rim and sheen inside them.
4. Ask KWin for `ext_background_effect_v1` (or its older KDE blur protocol) on that popup surface. Set the blur region to each glass panel's background rectangle, and subtract the rectangles occupied by child text, icons and images. That leaves foreground content crisp while the compositor blurs the actual scene behind the panel.
5. Update the popup buffer and blur region when panel geometry changes. Disable the effect cleanly when the parent surface closes or when the compositor does not advertise blur.

Why this is attractive for the first target: it uses the compositor's existing blur implementation and updates naturally as the parent window repaints. It avoids copying GPUI's private WGPU device/pipeline state. The trade-off is that this first backend is KWin/Wayland-specific; other Linux compositors and operating systems need a separate renderer backend or a graceful translucent-only fallback.

Important unknowns that still need a working KWin test: whether a full-window `xdg_popup` is accepted reliably, how it interacts with other popups and focus, and whether region subtraction produces the desired crisp text holes at fractional scale. This is a proposed architecture, not implemented functionality.

## What GPUI's current WGPU ordering tells us

The public GPUI source separates scene collection from rendering. A frame's quads are batched by draw order; the WGPU renderer draws opaque quads first, then iterates ordered primitive batches, issuing one instanced draw per quad batch. That gives a natural theoretical insertion point for a renderer-native blur pass immediately before a marked translucent panel quad. But Sunbird hooks the Discord-bundled renderer rather than compiling GPUI itself, so using that route would require a carefully validated Vulkan/WGPU command interception layer or a patched host renderer. It is not something a CSS theme can accomplish.
