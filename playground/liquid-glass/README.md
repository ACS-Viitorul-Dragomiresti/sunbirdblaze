# Silverglass / Mocha Glass Lab

A standalone, dependency-free browser playground for tuning the visual material used by Silverglass.

## Run it

Open `index.html` in Firefox, Waterfox, Chromium or another browser with CSS `backdrop-filter` support. No build step, server, account or external assets are required.

The playground includes a mock Discord scene with high-contrast message text and artwork behind a floating glass panel. Its material controls include the Translucence-inspired directional light angle and reflection depth, alongside the Mocha fill and blur settings. Adjust:

- Backdrop blur radius
- Mocha tint opacity
- Saturation and contrast
- Corner radius
- Meniscus / edge-light strength
- Specular sheen, reflection depth and directional light angle
- Shadow depth

Use **Copy CSS values** to copy the current blur, tint and radius declarations.

## What this test proves

It verifies the visual result of browser CSS `backdrop-filter`, surface tint, borders, gradients, highlights, and control behaviour. It is useful for choosing material values before porting them to Silverglass.

## What this test does not prove

Sunbird/Phoenix is a native Rust/GPUI application. This browser page does not exercise its WGPU renderer, its element-rule parser, or in-window GPU texture capture. A visually correct result here does **not** mean per-element blur works in Phoenix.

Native acceptance remains: place the glass panel over live Discord messages and an image; only the pixels behind the panel should blur while text/icons on the panel stay sharp, with the blur updating as the content moves.
