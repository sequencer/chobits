# Chobits Studio — IBM Carbon Frontend Design & Refinement Workflow

Chobits Studio (`studio/`) is built on the **IBM Carbon Design System v11** enterprise stack:

| Package | Role |
| --- | --- |
| `@carbon/react` | Core Carbon v11 UI components, `GlobalTheme` / `Theme` (`g10` + `g100`), UI Shell (`Header`, `Content`), 16-column `Grid`, `Layer`, forms, modals, tables, and `preview__IconIndicator` |
| `@carbon/ibm-products` | Enterprise patterns (`PageHeader`, `Tearsheet`, `TearsheetNarrow`, `SidePanel`, `ProductiveCard`, `NoDataEmptyState`, `NotFoundEmptyState`) |
| `@carbon/charts-react` | Data visualization (`DonutChart`, `MeterChart`, `SimpleBarChart`, `StackedBarChart`) wrapped in [`studio/src/components/CarbonCharts.tsx`](../studio/src/components/CarbonCharts.tsx) |
| `@carbon/icons-react` | Carbon icon library across all navigation, toolbar, editor, thread, and telemetry controls |
| `@ibm/plex` + `sass` | Local offline-bundled `IBM Plex Sans`, `IBM Plex Mono`, and `IBM Plex Serif` typography (`$font-path: '@ibm/plex'`, `$use-akamai-cdn: false`) |

---

## 1. Local Refinement Loop (Zero-Backend Demo Mode vs. Dev Auth Proxy)

Studio supports both a **zero-backend interactive demo mode** (for instant UI design iteration and static customer showcases without setting up real agents or Rust services) and a **local Rust backend loop**:

0. **Zero-setup UI Demo, Product Showcase & Fast Designer HMR (`http://127.0.0.1:5173`, zero backend/agent setup):**
   ```sh
   just demo-ui
   # or: nix develop -c sh -c 'cd studio && npm run dev:demo'
   ```
   Boots [`studio/src/demo/main.tsx`](../studio/src/demo/main.tsx), opening the pure static **Product Advertisement & Live Showcase Page** ([`PromoLandingPage.tsx`](../studio/src/demo/PromoLandingPage.tsx)) at `/` (with an interactive embedded Studio sandbox) and switching one-click (or via `/?studio=1` or any deep link like `/threads/th-58`) into **Full-Screen Studio Workbench** mode with sibling `<DemoOverlay />` (`Alt+Shift+D` or `?demo_ui=0` hides the pill for clean screenshots).
   Open `/?demo_scenario=preview` to try the [three preview plugins](workspace-previews.md#try-the-static-demo) using the bundled viewer applications and example files.
   Build the pure static showcase site (`studio/dist-demo/` with `404.html`, `_redirects`, `.nojekyll`, and OpenGraph tags — **0 bytes** shared with production `studio/dist/`):
   ```sh
   nix build .#chobits-studio-demo
   # or: nix develop -c sh -c 'cd studio && npm run build:demo'
   ```

1. **Terminal 1 — Backend + OIDC header proxy (`http://127.0.0.1:8080`):**
   ```sh
   just dev
   ```
   Starts `chobits serve --site-id dev` on `.chobits/run/proxy/http.sock` alongside [`scripts/dev-auth-proxy.py`](../scripts/dev-auth-proxy.py), which strips client `x-auth-*` headers and injects `X-Auth-Issuer` / `X-Auth-Subject`.

2. **Terminal 2 — Vite HMR (`http://127.0.0.1:5173`):**
   ```sh
   nix develop -c sh -c 'cd studio && npm run dev'
   ```
   [`studio/vite.config.ts`](../studio/vite.config.ts) proxies `/studio-banner.json` and `/api` (including SSE and WebSockets) to `CHOBITS_GATEWAY` (default `http://127.0.0.1:8080`).

3. **Multi-user testing for thread membership, spawn approvals, and execution holds**
   ```sh
   CHOBITS_AUTH_GATEWAY_SOCKET="$PWD/.chobits/run/proxy/http.sock" \
     CHOBITS_DEV_PROXY_LISTEN=127.0.0.1:8081 \
     CHOBITS_DEV_SUBJECT=bob \
     python3 scripts/dev-auth-proxy.py

   nix develop -c sh -c 'cd studio && CHOBITS_GATEWAY=http://127.0.0.1:8081 npx vite --port 5174'
   ```

4. **Multi-site testing for peering and Site Console**
   ```sh
   just demo
   ```

   For v3 design reviews, use the [cross-site example](architecture.md#example-of-a-cross-site-code-review)
   to check the participant list, shared post, remote invitations, and local artifact actions. Show
   the executing site and selected model on each spawn request. Keep the
   approval decision separate from the initial task and its execution status.
   The v3 demo exercises thread collaboration, remote invitations, Execution Gate holds, and artifact handoff.

---

## 2. Design & Implementation Rules

### A. Carbon Theme Pairing & Tokens (No Hardcoded Colors or Inline Styles)
- **Light Mode (`:root`, `html[data-theme="light"]`):** Carbon Gray 10 (`themes.$g10`) via `<GlobalTheme theme="g10">`. Use the gray background for the page and the white first layer for tiles and feeds.
- **Dark Mode (`html[data-theme="dark"]`):** Carbon `g100` (`themes.$g100`) via `<GlobalTheme theme="g100">`.
- **Top UI Shell Header:** Classic IBM Carbon `<Theme theme="g100"><Header>` in both light and dark modes, paired with `<Content>` for automatic `3rem` (`48px`) top offset.
- Consume Carbon CSS custom properties (`var(--cds-background)`, `var(--cds-layer-01)`, `var(--cds-layer-02)`, `var(--cds-border-subtle-01)`, `var(--cds-text-primary)`, `var(--cds-interactive)`, etc.), `$spacing-*` tokens, and `@include type.type-style(...)` in SCSS files. Avoid raw hex colors and avoid inline `style={{ ... }}` except for dynamic runtime dimensions/coordinates.

### B. Shell & Responsive Panel Bounds
Respect the clamped layout invariants in [`studio/src/lib/panelSizing.ts`](../studio/src/lib/panelSizing.ts):

| Bound | Default | Min | Max | Notes |
| --- | --- | --- | --- | --- |
| `leftWidth` | `288px` | `200px` | `520px` | Left navigation / project / virtual directory / wiki sidebar |
| `rightNarrowWidth` | `308px` | `248px` | `640px` | Thread info, thread secrets, agent runs telemetry, project members, wiki ToC |
| `rightWideWidth` | `560px` | `360px` | `1100px` | Workspace editor (`StudioEditorPane`) & DevTools |
| `fileBrowserWidth` | `244px` | `160px` | `460px` | File tree inside `StudioEditorPane` (editor surface `>= 200px`) |
| `devtoolsDetailHeight` | `220px` | `110px` | `520px` | Inspector detail split inside `DevtoolsSidebar` |
| `wikiSplitPct` | `50%` | `25%` | `75%` | Wiki editor/preview split |
| Fixed shell invariants | — | — | — | Carbon `Header` `48px` (`3rem`), right rail `44px`, center pane `>= 280px`, mobile `<= 920px` |

### C. Carbon Patterns, Accessibility & Localization
- **Page Layouts:** Use `@carbon/ibm-products` `PageHeader` and separate Carbon `<Grid>` / `<Column sm={...} md={...} lg={...}>` blocks per logical content group.
- **Classification vs Status:** Use Carbon `Tag` for classifications/roles/counts and `preview__IconIndicator` for runtime states (`succeeded`, `in-progress`, `pending`, `caution-minor`, `failed`).
- **Accessibility (WCAG 2.2 AA):** Provide `labelText` on every input/select/search, `iconDescription` on icon-only `Button`s, `label` on `IconButton`s, `data-modal-primary-focus` on primary modal fields, and `isCurrentPage` (no `href`) on active `BreadcrumbItem`s.
- **Localization (`i18n`):** Keep user-facing strings in [`studio/src/i18n/`](../studio/src/i18n/).

### D. Verification Gate
Before completing any UI change:
```sh
nix develop -c sh -c 'cd studio && npm run typecheck && npm test && npm run build'
```
When `studio/package-lock.json` changes, update `npmDepsHash` in [`pkgs/studio/package.nix`](../pkgs/studio/package.nix) and verify `nix build .#chobits-studio`.

---

## 3. Component Registry (`studio/src/`)

| Layer | Components | Source |
| --- | --- | --- |
| `01 · Foundation & Atoms` | Carbon SCSS + IBM Products SCSS + IBM Plex, `carbonSetup` | `studio/src/styles.scss`, `studio/src/lib/carbonSetup.ts` |
| `01 · Foundation & Atoms` | `CarbonCharts` (`CarbonQuotaMeter`, `CarbonProportionalMeter`, `CarbonDonutBreakdown`, `CarbonSimpleBarChart`, `CarbonStackedBarChart`), `Avatar`, `IdentityBadge`, `GfmMarkdown`, `PanelResizeHandle` | `studio/src/components/` |
| `02 · Shell & Navigation` | `Topbar` (`g100` Carbon `Header`), `App` (`GlobalTheme` + `Content`) | `studio/src/features/shell/Topbar.tsx`, `studio/src/App.tsx` |
| `02 · Shell & Navigation` | `LeftSidebar`, `WikiLeftSidebar`, `RightRailSwitcher` | `studio/src/features/sidebar/`, `studio/src/features/right-panel/RightRailSwitcher.tsx` |
| `03 · Thread collaboration` | `ThreadNotices`, `ThreadSummaryBox`, `ThreadTimeline` (`SidePanel` / `ComposedModal` chain viewer), `FuseReviewModal`, `ExecutionGateHoldCard`, `Composer` + `thread.scss` | `studio/src/features/thread/` |
| `04 · Right Workbench & Editor` | `ThreadInfoSidebar`, `ThreadInfoCard`, `ThreadSecretsSidebar`, `AgentRunsSidebar` (real lifecycle summary + unified Steps/Replay), `ActivityReplay`, `DevtoolsSidebar` (`Tabs` + real Profiler), `WikiTocSidebar` + `workbench.scss` | `studio/src/features/right-panel/` |
| `04 · Right Workbench & Editor` | `StudioEditorPane`, `MonacoSurface` (`IBM Plex Mono`), `FileBrowser`, `FileTree`, `GitBranchPopover`, `LanguagePicker`, `LineCounts` + `editor.scss` | `studio/src/features/editor/` |
| `05 · Tearsheets & Modals` | `NewThreadModal` (`Tearsheet`), `SpawnAgentModal` (`TearsheetNarrow`), `NewProjectModal` (`Modal`) + `modals.scss` | `studio/src/features/modals/` |
| `05 · Tearsheets & Modals` | `SiteConsoleModal` (`Tearsheet` + `Tabs`), `WorkerAccountsSection` (`CarbonQuotaMeter`), `TeamsSection`, `WebCliLoginModal` (`ComposedModal` PTY), `IdentityPopover` (cached Superformula image) | `studio/src/components/` |
| `06 · Screens & Dashboards` | `ActivityDashboard`, `ProjectDashboard`, `ProjectSettings`, `ProjectWikiPage`, `GlobalWikiDashboard`, `UserSettingsPage` + `dashboard.scss` | `studio/src/features/{dashboard,projects,settings}/` |
