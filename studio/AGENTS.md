# Studio Frontend Workflow Rules (IBM Carbon Design System)

All UI and frontend work in `studio/` is built on the **IBM Carbon Design System v11** stack documented in [docs/frontend-design-workflow.md](../docs/frontend-design-workflow.md) and guided by [.agents/skills/carbon-builder/SKILL.md](../.agents/skills/carbon-builder/SKILL.md). `studio/src/` is the single source of truth.

## Frontend Stack

- `@carbon/react` — Core Carbon v11 React UI components (`Header`, `Content`, `Grid`, `Column`, `Layer`, `Tile`, `Tabs`, `Modal`, `ComposedModal`, `Select`, `Search`, `Button`, `Tag`, `preview__IconIndicator`, etc.)
- `@carbon/ibm-products` — Enterprise UI patterns (`PageHeader`, `Tearsheet`, `TearsheetNarrow`, `SidePanel`, `ProductiveCard`, `NoDataEmptyState`, `NotFoundEmptyState`, `pkg`)
- `@carbon/charts-react` — Data visualizations via `studio/src/components/CarbonCharts.tsx` (`MeterChart`, `DonutChart`, `SimpleBarChart`, `StackedBarChart`)
- `@carbon/icons-react` — Official Carbon icon library (verify export names before importing)
- `@carbon/motion` (`@carbon/react/scss/motion`) — Carbon duration tokens (`$duration-fast-01`..`$duration-slow-02`, `durationFast01`..`durationSlow02`) and speed curves (`motion(standard|entrance|exit, productive|expressive)`)
- `IBM Plex` (`@ibm/plex`) — `IBM Plex Sans`, `IBM Plex Mono`, and `IBM Plex Serif` bundled locally via Sass

## Rules When Editing `studio/`

1. **Carbon tokens, motion & SCSS discipline:** Use Carbon theme custom properties (`var(--cds-*)`), `$spacing-*` tokens (`@use '@carbon/react/scss/spacing' as *;`), Carbon motion tokens & curves (`@use '@carbon/react/scss/motion' as *;` / `@carbon/motion` — never raw `ease` or handwritten `cubic-bezier(...)`), and `@include type.type-style(...)` (`@use '@carbon/react/scss/type';`) in `.scss` stylesheets (`studio/src/styles.scss` and feature `.scss` files). Never hardcode raw hex/RGB colors, avoid inline JSX `style={{ ... }}` except for dynamic runtime dimensions/coordinates, and verify contrast in both Light (`white`, `:root`) and Dark (`g100`, `html[data-theme="dark"]`) themes with the classic `g100` UI Shell `<Header>`.
2. **Carbon Grid, `Content`, and Status vs Classification:** Offset the fixed `<Header>` exclusively with Carbon's `<Content>` component. Use separate `<Grid>` / `<Column sm={...} md={...} lg={...}>` blocks for distinct logical content groups on page views. Use `Tag` for classification and `preview__IconIndicator` for live status.
3. **Respect shell & panel bounds:** Keep panels responsive within `studio/src/lib/panelSizing.ts` invariants (`leftWidth: 288px`, `rightNarrowWidth: 308px`, `rightWideWidth: 560px`, `rail: 44px`, center `>= 280px`, mobile `<= 920px`) with zero horizontal overflow.
4. **Accessibility & `i18n`:** Always supply `labelText` on form inputs/selects/searches, `iconDescription` on `hasIconOnly` `<Button>`s, `label` on `<IconButton>`s, and `isCurrentPage` (without `href`) on active `<BreadcrumbItem>`s. Keep user-facing strings in `studio/src/i18n/`.
5. **Verify before finishing:** Run `npm run typecheck && npm test && npm run build` inside `studio/` (under `nix develop`), and update `pkgs/studio/package.nix` `npmDepsHash` whenever `studio/package-lock.json` changes.
