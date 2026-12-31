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
