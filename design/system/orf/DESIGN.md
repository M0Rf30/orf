# orf Design System

orf is a Soulseek client, daemon (`orfd`) and streamer written in Rust. One gpui-ce codebase draws the Linux desktop app and the wasm32 build that `orfd` serves in the browser. No HTML or React UI ships. Every construct here is chosen so that it can be built from gpui primitives.

Logos are in `design/logo/`.

Base system: **a blend of `spotify` and `warm-editorial`** from the OpenDesign catalogue (not `linear-app`, which sonda already uses).

- From `spotify`: music-first density, album-led rows, a near-black canvas where the content carries the colour, a single saturated accent, flat tonal surfaces instead of lines.
- From `warm-editorial`: the paper light theme (never pure white, never pure black), a serif for display and titles, one warm accent, long line lengths avoided in favour of columns.
- What neither gives, and orf adds: **the string** (section 1), a power-user table density (28px rows, 1000+ rows), and state design for a network that drops.

---

## 1. Visual Theme & Atmosphere

**Name: the descent.** orf is Orpheus: you go down into a huge underworld of other people's shares, look, and bring something back. The interface is a warm underworld black ("night") or a parchment ("paper"). Nothing is blue, nothing is grey-cold, nothing is glass.

**Signature move, "the string".** One taut brass line, the lyre string, carries *everything that is in motion on the wire*. It is the only place brass appears besides the primary button, the active-nav mark and selection tint.

| Where | What the string is |
|---|---|
| Transfer row | 2px line, filled to the percentage, a 6px bead at the head. Remote-queued uses `--remote`, done uses `--success`, failed uses `--danger`. |
| Folder group header | The same string shows the folder's aggregate. |
| Stream buffer | 4px string with ranges: filled spans are what is on disk, a gap is "not yet", a vertical tick is the playhead, a bead is the download frontier, dashes mean "waiting for data". |
| Pipeline (Automation) | A vertical string through seven nodes: search, rank, download, verify, tag, import, library scan. Completed nodes are lit, the running node has the bead. |
| Navigation | A 2px brass mark on the left edge of the active rail item; on phone, 2px over the active tab icon. |
| Completion | One "pluck": the string pulses 1 to 1.8px width and back over 320ms when a file finishes. Once. |
| Mark | The logo is a lyre whose centre string descends past the soundbox. |

If it is not moving on the wire or marking "where you are", it is not brass.

**Mood.** Quiet, warm, dense. Music titles are set in a serif (an album is a work, not a row of data); everything numeric is a tabular sans. The app should feel like a record shop at night, not a control panel.

**What this is not.** No gradient hero, no glass, no neon, no purple, no emoji, no indigo. The brass accent is `#d9a441` (night) and `#b27a14` (paper), never `#6366f1`.

## 2. Color Palette & Roles

Both themes define the same roles (see `tokens.css`). Contrast ratios below were computed against the actual values.

### Surfaces (deepest first)

| Role | Night | Paper | Use |
|---|---|---|---|
| `--bg` | `#0c0a09` | `#e6dccb` | Window canvas, gaps between panels |
| `--panel` | `#131009` | `#f8f3ea` | Table bodies, lists, chat log |
| `--surface` | `#1a1612` | `#f0e9db` | Toolbars, rail, inputs, status bar, group headers |
| `--surface-2` | `#231e19` | `#e8dfcd` | Hover, selected-quiet, popovers |
| `--surface-3` | `#2d2721` | `#ddd2bd` | Pressed, chip fill, badge fill |
| `--overlay` | 66% black | 42% umber | Dialog scrim |

Elevation in night is a luminance step, not a shadow. Shadows exist only for popovers and dialogs.

### Text

| Role | Night | Paper | Min contrast (on any surface) |
|---|---|---|---|
| `--fg` | `#f4ede3` | `#1d1812` | 14.2 / 12.9 |
| `--fg-2` | `#d6cbbd` | `#3b3329` | 10.3 / 9.1 |
| `--muted` | `#a39786` | `#574d40` | 5.8 / 6.4 |
| `--meta` | `#9a8f7e` | `#655a4b` | 4.5+ / 4.5+ |

`--meta` is the lowest text role (timestamps, units, disabled). Nothing readable is dimmer. Placeholders use `--meta`.

### Accent: brass, "the string"

| Role | Night | Paper |
|---|---|---|
| `--accent` | `#d9a441` | `#b27a14` |
| `--accent-fg` (text/icons) | `#e8b95a` | `#84560a` |
| `--accent-on` (text on fill) | `#1b1204` | `#1d1812` |
| `--accent-tint` / `-2` | 13% / 24% | 12% / 22% |

Accent use: the string, the active mark, the one primary button per view, selection tint, focus ring, lossless badge, "on" state of switches and checks. Accent as text colour only for the one inline link style and numbers that are the point of a panel (the score). That is the budget. State is not brass.

Craft exemption (recorded in `manifest.json`): `accent-cap`. The "at most two accent uses" rule is relaxed to "one accent *role* per surface" because checkboxes, switches and sliders on a facet panel are functional on-states of the same role.

### State hues

| Role | Night | Paper | Means |
|---|---|---|---|
| `--success` | `#86bb6c` | `#2f6a1f` | Finished, free slot, online, reachable |
| `--warn` | `#ee8f4d` | `#964513` | Retrying, slow, long queue |
| `--danger` | `#f0706a` | `#b3322b` | Failed, refused, offline |
| `--remote` | `#84aecb` | `#2f6389` | Queued on the *other* side. Not our error, not ours to fix. |

Every one has a `-tint` (12 to 15% alpha) for banners and badges. State colour never appears alone: it always sits next to an icon and a word (accessibility).

### Quality tiers

Differ by luminance, not hue: `--q-lossless-*` brass tint (the only quality that earns accent), `--q-high-*` surface-3/fg-2, `--q-low-fg` meta.

### Chat roles

`--chat-self` brass-light, `--chat-op` success, `--chat-buddy` `#c9a8e6` (night) / `#6b3f9a` (paper), `--chat-system` meta, `--chat-mention-tint`. Other users use `--fg-2`; nicks are never assigned random colours.

### Covers

Remote albums have no art until a cover is fetched. The placeholder is `--cover-a` to `--cover-b` diagonal gradient with a music glyph. Real art replaces it unchanged in size.

## 3. Typography Rules

| Family | Role | Licence | Weights shipped |
|---|---|---|---|
| **Geist** | UI, data, tables | SIL OFL 1.1 | 400, 500, 600, 700 |
| **Geist Mono** | stream URLs, ids, kbd, cc, paths | SIL OFL 1.1 | 500, 600 |
| **Fraunces** | Display and music titles, wordmark | SIL OFL 1.1 | static 450, 600, italic 450 |

Licences are in `design/system/orf/fonts/OFL-Geist.txt` and `OFL-Fraunces.txt`. Geist is the font the user's aulos already embeds. Fraunces is instanced with `opsz 24, SOFT 50, WONK 0` (a calm, slightly soft old-style) from the OFL variable font, because gpui cannot select variable axes (see section 10).

Scale (px): 11 micro, 12 xs, 13 sm, **14 base**, 16 md, 20 lg, 28 xl, 40 2xl. Line height 1.4 for text, row height 28 for data.

| Style | Family | Size / weight | Where |
|---|---|---|---|
| Page title | Fraunces | 20 / 450 | Toolbar title |
| Album / folder title | Fraunces | 15 to 28 / 450 | Group header, stream hero, job title |
| Empty-state headline | Fraunces | 28 / 450 | "Go down and ask." |
| Body, row | Geist | 13 / 400 | Everything in tables |
| Label | Geist | 12 / 500 `--muted` | Field labels |
| Overline | Geist | 11 / 500, +0.06em, caps | Section headers, table heads |
| Numbers | Geist | same + `tnum` | Sizes, speeds, counts, times |
| Code | Geist Mono | 12 to 13 / 500 `zero` | URLs, ids, commands |

Rules: tabular figures on every number; no letter-spacing on body; the serif never goes below 15px; never serif for data columns; sentence case everywhere except the 11px overline; ellipsis with a `title` tooltip, never wrapping, in table cells; chat wraps.

## 4. Component Stylings

All heights are for desktop; phone raises controls to 40px.

### Window chrome
- **Titlebar** 44px, `--panel`. Left: brand (mark 26px + "orf" Fraunces 600 22px). Centre-left: **engine pill** ("Local engine" green dot, or "orfd · nas.lan:5030" in the browser). Right: live speeds (tabular), theme toggle, gear, user chip. On desktop it is also the drag region.
- **Rail** 208px, `--surface`. Groups with overline: Find (Search, Wishlist, Interests), Transfers (Downloads, Uploads, Streams, Automation), People (Browse Shares, User Info, Chat Rooms, Private Chat). Footer: Preferences, Log, Statistics. Row 32px; count badges are tabular; **live counts** (transfers running) use `--accent-fg`; others `--meta`.
- **Status bar** 26px, `--surface`: connection dot + state word, user count, port status, **mini stream** (title, 80px string, percent), platform, version. Never replaces the banner for errors.
- **Tab strip** 34px: search tabs, browse tabs, jobs. Close glyph always visible; the active tab has a 2px brass underline.

### Buttons
- **Primary** (`--accent` fill, `--accent-on` text): one per view. Search, Download folder, Sign in, Keep.
- **Default** (`--surface` fill, `--border-strong`): everything else.
- **Ghost** (no fill): toolbar-level secondary and destructive ("Revoke" in `--danger`).
- **Icon button** 28 (40 on phone), always carries `aria-label` in HTML; in gpui, a `tooltip` and an accessible name.
- **Toggle group** (User·Folder / Flat / Best match): segmented, active segment `--surface-3`.
- **Switch** 28×16, on = brass.

### Inputs
28px `--surface` fill, 1px `--border`, 5px radius. Focus ring is `--focus-ring` (2px gap + 2px `--accent-fg`). Errors: border `--danger` plus a message below, never colour alone. Search input is 36px.

### The string progress
`string(pct, variant)`: 2px track `--string-track`, fill `--accent` (variant colours above), 6px bead at the head when running. In a table the string sits in the Progress column with the percentage right-aligned in tabular figures. `lg` is 4px for streams.

### Lists and tables (the heart)
- Row 28px (22px in "compact"), 1px `--border-soft` between rows, hover `--surface-2`, selected `--accent-tint` + 2px brass inset on the left.
- Header 28px, overline type, sortable columns with a caret that is always visible, resizable.
- **Search results are grouped by user and folder**. A group has a **two-line header** (54px): cover 40px, serif title and **format badge** on line one; on line two `artist · year`, user, country code, speed, a slot indicator (`free slot` success, `Queue 14` warn), then the folder path in `--meta`. Actions on the right, always visible: **Play** and **Download folder · N**. Below it, file rows with the file number, name, format, bitrate (`16/44.1`), length, size and per-row play / download icons.
- Collapsed groups show "N more files · size" as a link row.
- **Downloads**: group header per folder (`two` variant) with aggregate string; file rows with status icon + word (Finished, Transferring, Waiting, Queued remotely `#14 of 61`, Refused, Retry in 42 s, User offline), string, size, speed, ETA or queue place, per-row actions (retry, pause, remove, reveal).
- **1000+ rows**: virtualised; group header and file rows are separate list items of fixed height (`uniform_list` requirement). A sticky group title is optional.

### Facets (search)
Left panel 208px: Free-slot / trusted switches, Format with counts, Bitrate and Size and Length range sliders (two thumbs on a string), Country chips, Include / Exclude text. "Reset" is a link in the header. On phone it collapses to a **Filters · N** button opening a sheet.

### Badges
11px caps, 3px radius, `--surface-3` fill. Variants: `lossless` (brass tint, brass text), `ok`, `warn`, `bad`, `remote`, `plain`. Never a pure colour block with white text.

### Banners
Full-width strip under the toolbar, `--*-tint` fill, icon, **bold lead sentence**, rest, actions on the right. Variants `ok / warn / bad / remote`. They carry the recovery action ("Reconnect now", "Retry search"). Only one banner at a time per view; the most severe wins.

### Empty states
Centred, 28px serif headline written as a sentence ("Go down and ask."), one muted paragraph, one primary action, one secondary link, optional recent list. The line-art lyre sits above (stroke only, `--meta` with the centre string in `--accent`).

### Skeletons
Row-shaped blocks in `--surface-2` with a 1.4s shimmer (a moving gradient). Used only while a request is in flight; always replaced by real content or an error.

### Dialogs, menus, popovers
- Dialog 460 wide (440 for forms), `--surface`, 12px radius, `--shadow-dialog`, header with title and close, footer with right-aligned actions, scrim `--overlay`. Esc closes. Focus is trapped.
- Context menu 220 wide, `--surface-2`, 8px radius, `--shadow-pop`, 28px items with icon, label, and key hint in kbd.
- Command popup (chat `/`): anchored above the composer, filters as you type.
- Toast: bottom-left, 4s, never the only signal for an error.

### Chat
Time (tabular, `--meta`) · nick (right-aligned 132px column, role colour) · text (wraps). Own nick in `--chat-self`; mention row `--chat-mention-tint` with a 2px brass inset; system lines `--chat-system`. `slsk://` links are underlined in `--accent-fg`. Members pane groups Operators / Buddies / Everyone with counts. Anti-shout and spam-filter state in the composer footer.

### The descent (Automation)
Left, a jobs list: serif job title, artist · year, status line (icon, word), one string. Right, the selected job: title, actions (Pause, Skip candidate, Open folder); a vertical string timeline through the seven stages; and the candidate table with rank (serif numeral), user and folder, format, tracks, durations, source, **score**. The top candidate has the brass inset. A **"Why X is first"** card lists each criterion with its points and its own string, so the choice is never a black box. Rejected candidates stay visible, dimmed, with the reason ("22 ≠ 9 tracks").

### Streams (now playing)
Hero: 168px cover, "Now streaming" overline, serif title (40px), artist · album · year, actions (Keep, Play in aulos, Add to rmpd, Discard). Below, the **stream string** with ranges, the playhead and the frontier, a status badge ("Playing", "Waiting for data at 3:42"), and a key-value list (Source, Size, Ranges, Stream URL with copy, Players, Next). On the right a queue with a mini string per item, and tabs Queue / Players / Cache. The cache bar in the toolbar names the LRU rule.

### Preferences
Left nav 208 (Soulseek, Interface, orf groups), page with 640px readable columns of `field` rows: label and hint on the left, control on the right. A sticky footer shows "Settings saved to orf.toml" or "2 unsaved changes", with Apply. Daemon & API and Integrations are first-class sections (API keys with role and CIDR; OpenSubsonic servers; rmpd; webhooks with last delivery).

### Icons
Phosphor (MIT) regular, 1.5px stroke look at 16 and 20px, as `.svg` assets drawn with `svg().path(..)`. Glyph use is functional only. No emoji.

## 5. Layout Principles

Desktop minimum 1100×700; target 1440×900.

```
┌ titlebar 44 ───────────────────────────────────────────────┐
├ rail 208 ┬ [tabs 34] [toolbar 44] [banner]  ┬ buddies 248? ┤
│          │ facets 208? │ content            │              │
├──────────┴─────────────────────────────────┴──────────────┤
└ status 26 ─────────────────────────────────────────────────┘
```

- 4px spacing grid; paddings 8/12/16/24. Content is flush to its panel; no card-in-card.
- The buddies pane (248) shows on Interests and Private Chat only. On other screens the same people are one click away from the rail.
- Tables use CSS-grid style columns: fixed px for numeric columns, one `minmax(0,1fr)` for the name.
- **Phone (≤760px)**: rail and buddies become a bottom tab bar with five items (Search, Downloads, Streams, Chat, More); the titlebar shrinks to 52px; tables become cards (title, meta line, string, actions); facets move to a **Filters** sheet; settings navigation becomes a select; touch targets are 40 to 48px. The bottom bar's active item has the 2px brass mark over the icon.
- **Browser build**: identical layout; engine pill reads `orfd · host:port`; desktop-only items (tray, notifications, single-instance, shared-folder picker) are hidden or replaced by an explanation (section 10).

## 6. Depth & Elevation

| Level | Night | Paper |
|---|---|---|
| Canvas | `--bg` | `--bg` |
| Panel | `--panel` | `--panel` |
| Chrome (toolbar, rail) | `--surface` | `--surface` |
| Hover, popover base | `--surface-2` | `--surface-2` |
| Popover | `--shadow-pop` | same, lighter |
| Dialog | `--shadow-dialog` + scrim | same |

Borders are 1px hairlines (`--border`, `--border-soft`). No blur, no backdrop-filter, no inner glow. A faint vertical brass line (the "descent") on first-run screens is a 2px linear-gradient `--accent` to transparent at 25% opacity, behind the card.

## 7. Do's and Don'ts

### Do
- Keep the string the *only* animated brass element. When something moves on the wire, it moves along the string.
- Show status as icon + word + colour. "Queued remotely #14 of 61" beats a grey clock.
- Say whose problem it is: `--remote` for the other side's queue, `--warn` for slow, `--danger` for failed, with the next action.
- Keep actions visible: Play, Download folder, Retry, Reconnect. No hover-only discoverability. Hover only adds a tint.
- Set music titles in the serif, data in the sans, ids in the mono.
- Write sentences: "Go down and ask." "Nothing coming up from below." "No user called velvet_ferri."
- Design the empty, loading, error, offline, long-text, and 1000+ row cases at the same time as the happy path.
- Use tabular figures for every number in a column.

### Don't
- Don't use brass for decoration, headings, icons in the rail, or hover.
- Don't pair state colours with nothing: a red dot alone, a green row alone.
- Don't use pure `#000` or `#fff`, any indigo, glass, blur, gradients on surfaces, or emoji.
- Don't reorder results under the cursor while a search is running; new users append, and a banner says so.
- Don't hide failure in a toast. Failures sit on the row, in a banner, or in the status bar.
- Don't use the serif for numbers or for anything below 15px.
- Don't add a hero, a stat-card wall, or a "Welcome back" greeting.

## 8. Responsive Behavior

| Width | Layout |
|---|---|
| ≥1100 | Full: rail + content (+ facets or buddies) |
| 761 to 1099 | Rail collapses to 52px icons; facets become a drawer; buddies pane off |
| ≤760 | Phone: bottom tab bar, cards for tables, sheets for facets, 40px controls, group header on two lines, composer sticks to the keyboard |

Phone chat shows time and nick on one line with the text below at full width. Phone automation shows the job list and the detail as two stacked views.

## 9. Agent Prompt Guide

### Quick reference
- Canvas `--bg`, panels `--panel`, headers `--surface`, hover `--surface-2`.
- Text `--fg` / `--fg-2`, labels `--muted`, timestamps `--meta`.
- Brass: the string, the active mark, one primary button, selection tint, focus ring. Nothing else.
- State: green finished, orange slow, red failed, blue "queued on their side".
- Titles of music in Fraunces, data in Geist, ids in Geist Mono.

### Example prompts
- "Search result group header: 54px, `--surface`, 40px cover, Fraunces 450 15px title and a lossless badge; line two in Geist 12 `--muted`: artist · year, user, `IT`, `4.8 MB/s`, `free slot` in `--success`, folder path in `--meta`. Right side: Play (default) and Download folder · 9 (primary)."
- "Transfer row: 28px; icon + status word, a 2px string with a 6px bead at 63%, tabular size and speed, ETA, actions pause and remove. Selected: `--accent-tint` with a 2px brass inset."
- "Stream string: 4px, filled ranges `--accent`, gaps `--string-track`, playhead 12px tick in `--fg`, frontier bead 10px, dashed gap segment when waiting for data, labels in tabular `--meta`."

### Screens and states index

| Screen | File | States (shots `<name>-<state>-<theme>.png`) |
|---|---|---|
| Search | `search.html` | default, loading, empty, noresults, error, offline, huge, menu |
| Downloads | `transfers.html?view=down` | default, empty, loading, offline, retry, huge |
| Uploads | `transfers.html?view=up` | default, empty |
| Streams | `streams.html` | playing, seek, waiting, moov, error, empty |
| Automation | `automation.html` | running, fallback, done, ratelimit, empty, loading |
| Browse shares | `browse.html` | folder, locked, loading, error, huge, empty |
| User info | `user.html` | profile, empty, loading, error |
| Chat rooms | `chat.html` | default, cmd, loading, offline, kicked |
| Private chat | `chat.html?view=pm` | default |
| Interests | `interests.html` | default, empty, offline |
| Wishlist | `wishlist.html` | default, empty, add, error |
| Preferences | `prefs.html?section=` | network, shares, daemon, integrations, unsaved |
| Connect | `connect.html?state=` | firstrun, connecting, disconnected, loginfail, portcheck, portok, web, weberror |

Phone variants (`-phone-`) exist for the main flows. Every screenshot has `-dark` and `-light`.

## 10. gpui implementation notes

Crate layout suggestion: `crates/orf-ui/src/{theme.rs, assets.rs, components/, screens/}`; the same crate builds for native and `wasm32-unknown-unknown`. gpui-ce 0.3.0 is `gpui = { package = "gpui-ce", version = "0.3.0" }`.

### Tokens → `Theme`

One field per custom property, snake_case, `gpui::Rgba` for colours (alpha preserved), set as a global; read with `cx.theme()`. Metrics are `const` in `theme::metric`; weights in `theme::weight`.

```rust
pub struct Theme {
    pub name: ThemeName,            // Night | Paper
    // surfaces
    pub bg: Rgba, pub panel: Rgba, pub surface: Rgba,
    pub surface_2: Rgba, pub surface_3: Rgba, pub overlay: Rgba,
    // text
    pub fg: Rgba, pub fg_2: Rgba, pub muted: Rgba, pub meta: Rgba,
    // lines
    pub border: Rgba, pub border_soft: Rgba, pub border_strong: Rgba,
    // accent
    pub accent: Rgba, pub accent_fg: Rgba, pub accent_on: Rgba, pub accent_hover: Rgba,
    pub accent_tint: Rgba, pub accent_tint_2: Rgba, pub string_track: Rgba,
    // state
    pub success: Rgba, pub warn: Rgba, pub danger: Rgba, pub remote: Rgba,
    pub success_tint: Rgba, pub warn_tint: Rgba, pub danger_tint: Rgba, pub remote_tint: Rgba,
    // quality, chat, cover
    pub q_lossless_bg: Rgba, pub q_lossless_fg: Rgba, pub q_high_bg: Rgba, pub q_high_fg: Rgba, pub q_low_fg: Rgba,
    pub chat_self: Rgba, pub chat_op: Rgba, pub chat_buddy: Rgba, pub chat_system: Rgba, pub chat_mention_tint: Rgba,
    pub cover_a: Rgba, pub cover_b: Rgba,
    // elevation
    pub shadow_pop: [BoxShadow; 2], pub shadow_dialog: [BoxShadow; 2],
}
pub mod metric {
    pub const TITLEBAR: f32 = 44.; pub const TABS: f32 = 34.; pub const TOOLBAR: f32 = 44.; pub const STATUS: f32 = 26.;
    pub const ROW: f32 = 28.; pub const ROW_GROUP: f32 = 36.; pub const ROW_GROUP_TWO: f32 = 54.;
    pub const CONTROL: f32 = 28.; pub const CONTROL_TOUCH: f32 = 44.;
    pub const RAIL: f32 = 208.; pub const RAIL_COLLAPSED: f32 = 52.; pub const BUDDIES: f32 = 248.;
    pub const STRING: f32 = 2.; pub const STRING_LG: f32 = 4.; pub const BEAD: f32 = 10.;
}
```

A test parses `tokens.css` and asserts every colour and metric against the Rust values (the pattern sonda uses), so the two files change together. Switching theme replaces the global and calls `cx.refresh_windows()`; there is no per-component dark/light branch.

### Fonts

Embed with `cx.text_system().add_fonts(...)` from `assets/fonts` (the same files as in `design/system/orf/fonts`): Geist 400/500/600/700, Geist Mono 500/600, Fraunces 450/600 and italic 450. Family names are exactly `"Geist"`, `"Geist Mono"`, `"Fraunces"`. Fraunces is shipped as **static instances** because gpui cannot select variable axes (opsz/SOFT/WONK); weight 450 is therefore a separate file and is requested with `FontWeight(450.)` or, if the face is registered as 400, by family only. `tnum` and `zero` are applied with `font_features(FontFeatures(Arc::new(vec![("tnum".into(), 1)])))` on a `.num()` helper, and every numeric cell goes through it. On wasm the fonts are embedded in the binary with `include_bytes!`; the three families come to roughly 1.2 MB before compression.

### Component → gpui element

| Component | gpui |
|---|---|
| Window, shell | `div().flex().flex_col().size_full()`; grid area via nested `flex_row`; rail and buddies fixed `w(px())`, content `flex_1().min_w_0()` |
| Titlebar | `div().h(px(44.)).window_control_area(WindowControlArea::Drag)` on desktop, plain `div` on wasm |
| Rail item | `div().id(..).on_click(..)`, `svg().path(icon)` + `div().child(label)`; the brass mark is an absolute `div().w(px(2.)).bg(accent)` |
| String progress | track `div().h(px(2.)).w_full().bg(string_track).relative()`; fill `div().absolute().left_0().h_full().w(relative(pct)).bg(accent)`; bead `div().absolute().left(relative(pct)).size(px(6.)).rounded_full()` |
| Stream buffer | same, with one absolutely-positioned `div` per range from `Vec<Range<f32>>`; playhead and frontier are further absolute children; the "waiting" gap is a segment with a dashed `border_dashed()` |
| Pluck | `with_animation("pluck", Animation::new(Duration::from_millis(320)).with_easing(ease_out), \|el, t\| el.h(px(2. + 0.8 * (1. - (2.*t-1.).abs()))))` once on state change to Finished |
| Results, transfers | `gpui::list(ListState)` over a flat `Vec<Row>` where `Row` is `Group(..)`, `File(..)` or `MoreLink(..)`. Heights differ (group 54, file 28), so `ListState` measures items; call `remeasure()` when filters or sort change. Use `uniform_list` where all rows are equal (chat members, cache list, Browse file table at 28px) |
| Table header | `div().flex().h(px(28.))`; columns share a `Columns` struct (px or flex) used by header and rows alike |
| Badge | `div().px(px(5.)).h(px(16.)).rounded(px(3.)).text_size(px(11.)).bg(..).text_color(..)` |
| Button | `div().id().h(px(28.)).px(px(10.)).rounded(px(5.)).border_1().border_color(border_strong).bg(surface).hover(\|s\| s.bg(surface_2)).active(\|s\| s.bg(surface_3)).on_click(..)`; primary swaps fills; keyboard activation through `focusable()` + `on_action` |
| Switch | `div().w(px(28.)).h(px(16.)).rounded_full()` with an absolute 12px knob at `left(px(2.))` or `left(px(14.))`, tweened 150ms |
| Text input | gpui-ce has no stock single-line input; port the text input from `gpui` examples/`gpui-component`-style `TextInput` (focus handle, selection, IME `EntityInputHandler`) and style it as the inputs above. On wasm, IME composition relies on the same handler. |
| Range slider | `div` track + two draggable thumbs, `on_mouse_down` / `on_drag`, values stored as `Range<f32>` |
| Dialog, menu, popover | `deferred(div()..).with_priority(1)` anchored with `anchored()`; `shadow_dialog`/`shadow_pop` via `.shadow(vec![BoxShadow { .. }])`; scrim is a full-size `div().bg(overlay)` that closes on click; menus use `Window::on_mouse_down_out` |
| Tooltip | `.tooltip(\|window, cx\| ..)` |
| Cover | `img(path)` when fetched; otherwise a `div().bg(linear_gradient(135., linear_color_stop(cover_a, 0.), linear_color_stop(cover_b, 1.)))` with a centred `svg()` glyph |
| Icons | `svg().path("icons/<name>.svg").size(px(16.)).text_color(..)`; assets are the Phosphor set embedded with `rust-embed` through an `AssetSource` |
| Skeleton | rows of `div().bg(surface_2)` with an `Animation` repeating 1.4s that offsets a `linear_gradient` stop |
| Chat | `list(ListState)` with bottom alignment and `scroll_to_reveal_item` for tail-follow; each message is a `StyledText` with `TextRun`s for links and mentions; selection of text across messages is **not** in gpui-ce's `StyledText`, so implement per-message selection and "Copy" in the context menu |
| Empty state | `div().flex().flex_col().items_center().justify_center().gap_3()`; the lyre is an `svg()` file |
| Toast | absolutely positioned layer in the root, driven by a `VecDeque<Toast>` and timers |
| Phone layout | no media queries; choose by `window.viewport_size().width < px(760.)` in `render` and render the `Phone*` variant (bottom `TabBar`, card rows, `Sheet`) |

### Interaction and a11y
- Every interactive element is a `focusable` element in a tab order; Esc closes dialogs and menus; Ctrl+F focuses search; arrows move row selection; Space plays; Enter downloads. Shortcuts are registered as `KeyBinding`s and shown as `kbd`.
- Focus ring is a 2px outline using `--focus-ring`. Reduced motion: when set, the pluck, shimmer and tween durations are 0.
- Text contrast was checked (AA 4.5:1): worst case `--meta` on `--surface-2` in night.

### Motion
Durations 100 (hover), 150 (switch, panel), 220 (enter), 320 (pluck); easing `cubic-bezier(0.2, 0.7, 0.2, 1)`. Only `opacity`, `translate` and the string width animate. The string width **eases**, it does not jump; progress updates arrive about 4 times a second and are interpolated between ticks.

### States matrix

| State | Rule |
|---|---|
| Empty | Serif sentence, one action |
| Loading | Skeleton rows, never a lone spinner. Searches show a banner "Searching…" with elapsed time and a Stop button, and results append |
| No results | Say which word or filter killed it: "Drop `zzzq`", "Reset filters", "Add to wishlist" |
| Error | Banner with the reason and the retry action; the content already received stays |
| Offline | Titlebar dot red, banner "Offline. 17 downloads are held…", status bar "server unreachable", actions to reconnect; queue is kept |
| Long text | Ellipsis plus tooltip; chat wraps; paths truncate in the middle |
| 1000+ rows | Virtualised; group header + file rows; "N more files" link rows collapse long folders |
| Reconnecting | Countdown "in 12 s", Reconnect now, Work offline |
| Remote queue | `--remote`, "Queued remotely #14 of 61", never red |

### Caveats for the implementer
1. **No blur, backdrop-filter, filters, blend modes.** The design avoids them everywhere; popovers are opaque.
2. **Variable fonts** are not usable; Fraunces ships as static instances (450, 600, italic 450).
3. **Variable-height virtual lists**: results mix 54px headers and 28px rows, so they need `list()` with `ListState`; `uniform_list` only works if the group header becomes a fixed-height item of the same height as file rows. Do not nest lists.
4. **Text selection** across a chat log and inline links need a custom text element; plan per-message selection.
5. **Text input** (single line, IME) must be written or ported; the search box, chat composer, filters and every settings field depend on it.
6. **Wasm**: no native file dialogs. "Add shared folder" is a path typed into the daemon (it shares from the daemon's disk), the browser build never shares from the browser machine. Notifications, tray and single-instance are hidden. Fonts and icons are embedded. `localStorage` stores only the orfd address and the API key.
7. **Dark/light** is a runtime global swap. Both palettes share role names; there is no theme branching in components.
8. **Tabular figures** (`tnum`) require the font feature to be honoured by the text shaper; if it is not on wasm, fall back to right-aligning numerics in fixed-width columns.
9. **Animation** uses `with_animation`; keep to one running string tween per visible row, and stop animating rows that scroll off-screen.

### Assets

```
design/logo/orf-wordmark-{dark,light}.svg   wordmark, "orf" outlined from Fraunces 600 (OFL)
design/logo/orf-icon-{dark,light}.svg       app icon, 512px rounded square
design/logo/orf-mark-{dark,light}.svg       bare mark
design/system/orf/fonts/                    Geist, Geist Mono, Fraunces static, OFL texts
```
