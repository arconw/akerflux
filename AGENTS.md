# Agent Rules

- Write everything (docs, code, comments) in English.
- Docs go in `docs/`, keep them short.
- Architecture: short, with Mermaid diagrams in `.md`.

## Design first

- Any change that affects the interface (`ui/`, UI copy, layout, colors, fonts, user-visible behavior) starts by updating the design in `design/`. Get approval from Arcon before implementing it.
- `design/src/pages/` shows the current app. Proposals go to `design/src/pages/issues/`, one page per issue, named `issue-<number>-<slug>.html`. Each page shows only the part the change affects.
- Ground designs in real behavior: Rust and Slint sources, not only screenshots.
- Design pages live in `design/`, not in `docs/`. Build with `cd design && npm run build` and commit the sources together with `design/dist/`.
