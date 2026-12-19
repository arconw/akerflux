# Akerflux design

Static design of the Akerflux UI: colors, typography, components, app, settings, and dialogs. Plain HTML, CSS and JS, compiled from sections in `src/`.

## Build

```sh
cd design
npm install
npm run build   # writes dist/
```

`dist/` is committed, so the pages open without a build: `dist/index.html`.

## Layout

- `src/pages/` — one file per page. The first line is `<!-- @title: ... -->`.
- `src/partials/` — sections, included with `<!-- @include path -->`.
- `src/styles/` — SCSS. `_tokens.scss` mirrors `ui/theme.slint`.
- `src/scripts/` — `core.js` (settings, theme, generic controls, loaders), `app.js`, `settings.js`, `presets.js` (permission presets). Concatenated in the order set in `build.mjs`.
- `build.mjs` — the compiler. It inlines `{{icon:name}}` from `ui/icons`, expands `{{cells:n}}` for loaders, and compiles Sass.

## Rules

- Current pages show the app as it is now.
- Sizes, ranges and states come from `ui/*.slint` and the Rust controller, not only from screenshots.
- Any interface change starts here and needs approval first (see the root `AGENTS.md`).

## Controls

| Markup | Behavior |
| --- | --- |
| `.stepper[data-setting=KEY]` | Setting from `AK.settings` in `core.js`, ranges as in Settings |
| `.stepper[data-min][data-max][data-step][data-value]` | Local stepper |
| `[data-segmented][data-store=NAME]` | Segmented; `data-value` on each button; `data-store="theme"` switches the theme |
| `[role=switch]`, `.check` | Toggle; `data-store` saves the state |
| `.dropdown[data-dropdown]` | Dropdown: `.dropdown__btn` with `data-toggle`, `.dropdown__menu[data-popover]` |
| `[data-toggle="#id"]` | Shows or hides `#id` |
| `[data-collapse-target="#id"]` | Collapses or expands a list |
| `[data-tabs]` with `[data-tab]`, `[data-pane]` | Tabs; `[data-title]` follows the active tab |
| `.expandable` with `[data-expand]` | Expandable block |
| `[data-reset-settings]` | Resets the font and layout settings |

Settings and the theme are saved in `localStorage` under `akerflux.design.*`. Clearing site data resets the design.

## Walkthrough coverage

The app preview includes separate Git and File Diff tabs, folder and file navigation, transcript selection, collapsed tool calls, MCP connections and permission presets. Permission groups and operation IDs come from `akerflux --json catalog`.

## Not covered from screenshots

- Terminal, diff and plugin view are built from source, not from screenshots.
- Effort and Mode dropdowns show only the selected value. Other options were not captured.
- The confirmation dialog wording comes from source strings only.
