# tectr: design system decisions

Last updated: 2026-11-10.

`architecture.md` covers how tectr is built. This file records how the desktop and iOS apps keep one design language while each feels native. The work itself lives in `design/`.

Statuses match `architecture.md`:

- **Settled**: explicitly agreed.
- **Proposed**: recommended and not yet explicitly confirmed. Change it freely.

The desktop layout isn't settled. The iOS layout is under iOS layout below.

## Approach

Share the design decisions, not the components. No UI library renders native SwiftUI and web UI from one codebase without losing the native feel. So both apps use the same tokens and rules, and each builds its own components. (Proposed)

| Layer | Approach | Examples |
|---|---|---|
| Identical everywhere | Generated from one source, or kept in shared Rust | Colors, status meanings and icons, wording, Geist Mono for code, diff and syntax colors |
| Same role, different values | Same token names, set per platform | Type sizes, spacing, radius, motion, row height |
| Platform-owned | No attempt to match | Navigation, glass, gestures, hover, hotkeys |

## Decisions

| Decision | Status | Why |
|---|---|---|
| The iOS app targets iOS 26 and later | Settled | Liquid Glass needs no fallback code. Losing older iOS should matter little for a new developer tool |
| Light and dark mode both exist from the start | Settled | Every token and component is designed for both from day one |
| The desktop UI uses React with Base UI | Settled | Largest ecosystem, and Base UI gives behavior and accessibility without a look to fight. Only the sheets use it so far |
| No shadcn default styling on desktop | Proposed | The original brief was not to look like every other recent app |
| No third-party UI kit on iOS | Proposed | SwiftUI components are what make it feel native. Drop to UIKit only if the streaming transcript or diffs need it, which needs a performance test |
| Tokens use a small dependency-free script, not Style Dictionary | Proposed | About 70 tokens, and light/dark outputs would need custom formats anyway. Revisit if outputs multiply |
| Generated token files are committed, with a check for drift | Proposed | iOS builds then don't need Node, which also avoids the Xcode and mise pitfall in `architecture.md`. UniFFI bindings stay out of git as planned |
| Desktop imports `design/tokens/generated/tokens.css` directly, while iOS gets generated files inside its package | Proposed | Vite can read the file where it is, so no copy can drift. A Swift package can't reach outside its folder |
| iOS colors are generated as code rather than an asset catalog: a `Palette` for each of tectr's own themes, read through `ThemeColor`, which looks the role up in the palette in the environment when it's drawn | Proposed | Names are checked by the compiler, and there's no lookup that can fail silently. Going through the environment lets the theme change at runtime while views still write `.foregroundStyle(.textSecondary)`. Other themes arrive as colors by token name, the shape the settings crate resolves, and `Palette(colors:)` refuses one with a color missing. Icons stay in a catalog, which is what gives them vector scaling and template rendering |
| Highlighting and diffing run in Rust, which sends spans labelled by role (`keyword`, `added`) | Settled | Both apps get the same result, and each maps roles to tokens. This also meets the off-UI-thread rule. Highlighting is built in `crates/highlight`. Diffs come from git on the daemon, as hunks of lines, which the app highlights one side at a time (see Diff tabs in `architecture.md`) |
| Status icons are drawn by hand, and other desktop icons come from Lucide through one `Icon` component | Built | Status icons need the cut-outs, one color for iOS templates, and layers to move between states, which no library has. Lucide covers the rest at a 1.5px stroke, and only `ui/Icon.tsx` imports it, so an icon can be swapped or drawn in one place. iOS uses SF Symbols |
| Components have the same names, parts, and states on both platforms | Proposed | People and agents can talk about one `RequestCard`. See `design/spec/components.md` |
| The logo is the Joint mark, a T-shaped tenon set into a block, in one color | Settled | Tectonics, the craft of joining parts, is where the name comes from. One color lets it follow any theme. Drafts are in `design/mockups/logo/` |
| App icons are the light mark on a dark tile, and the name is Inter SemiBold, outlined. Debug builds of the iOS app are a separate app, tectr dev, on a green tile | Proposed | The dark tile matches the near-black direction and keeps purple for primary actions. Outlining means no logo file depends on an installed font. The green tile tells a build from Xcode apart from the TestFlight one on the same phone |
| Both apps use a Liquid Glass app icon from an Icon Composer document, with the flat `.icns` as the fallback on older macOS | Proposed | It's how app icons look on macOS 26 and iOS 26. The build generates the document, so it stays in step with the mark and the tokens. Tauri compiles it into `Assets.car`, and iOS needs no flat icon because it targets iOS 26 |
| Fonts are bundled, not loaded from a CDN | Proposed | Instant startup, and it works offline. Desktop uses Fontsource's Inter and Geist Mono packages, and iOS ships a Geist Mono TTF with its license. The mockups and preview page use Google Fonts only for convenience |
| Both apps follow the system appearance, with a manual override | Proposed | Expected on both platforms. Both have it in their appearance settings |
| The iOS app offers the same themes as the desktop, with its own dark and light picks kept on the device | Settled | People asked to choose on the phone too. The list will come from the settings crate through the engine. Until then the app bundles the resolved built-in themes in `Tectr/Mock/themes.json` |
| Desktop offers other people's themes alongside its own | Settled | People asked to choose. Tectr's own two stay the default, and everything in Color below that's about the look applies to those two |

## Liquid Glass

The rule is **content is ours, chrome is Apple's**. (Proposed)

- **Glass:** the tab bar, toolbars, floating buttons, and sheets, mostly from standard SwiftUI components.
- **Our design:** transcripts, diffs, and rows sit on our surface tokens. Guides on Liquid Glass also say to use it on controls and navigation, not content backgrounds.
- **Purple:** only on the primary action, not as a tint on every glass element.
- **Desktop stays opaque:** native glass behind a Tauri webview needs the macOS private API, which has App Store implications.
- **Desktop title bar:** none. The window uses macOS's overlay style, so the app's content reaches the top edge and only the native traffic lights float over the top of the sidebar, which leaves room for them. Nothing is drawn in HTML in its place: the window moves by its empty space, the gaps around the panel, the sidebar's top and the tab bar, marked `data-tauri-drag-region`. The window behind is colored `surface.base`. The sidebar and the gaps around the panel carry a gradient from `surface.raised` with a hint of `accent.solid` at the top down to `surface.base`. Light themes keep raised about equal to base, so there it runs from `surface.panel` down to a little below base, toward `text.primary`. It's mostly lightness so it still matches the neutral panel. A faint film grain lies over it, a noise mask over `text.primary` so it works on every theme. Their strengths are `appearance.layout.gradient` and `appearance.layout.grain`. The panel sits above it on `shadow.panel`, a small soft shadow, with a tight one in the same color under it, since the gaps at the window's edges are narrower than the soft one's blur. The message box lifts off the panel on `shadow.raised`, a dark shadow all around it that stands in for its border, with focus or without. Once there's a transcript it floats over the transcript's bottom, so the text and its scroll bar run to the bottom of the pane and fade out behind the box. The sidebars shade rows with translucent `text.primary` rather than the opaque control fills, which would show as gray patches on the tint. macOS still shows a bar when the pointer reaches the top in full screen, and draws it in a separate window, so `color_title_bar` in `apps/dsk/src-tauri/src/main.rs` colors it through private AppKit views, and keeps the bar's view clear when windowed, where it lies over the content, as Ghostty does. If a macOS update renames them, the full-screen bar falls back to the system's color. This is the workspace's only `unsafe` code, so `dsk` uses `deny` where other crates use `forbid`.

How glass looks over near-black and over our light surfaces is untested. HTML can't show it, so it has to be judged in a real SwiftUI screen on a device.

## iOS layout

The phone and iPad app does nearly everything the desktop does. (Settled) What it leaves out is on purpose: pairing another machine starts on that machine, because `start_pairing` refuses remote clients, and keybinds and vim keys wait for an iPad with a keyboard.

| Decision | Status | Why |
|---|---|---|
| iPhone and iPad from the start, in a two-column `NavigationSplitView`: the device tree, then the topic | Settled | On iPhone it collapses into one stack at no cost, and on iPad it sits side by side like the desktop's sidebar and pane |
| Content sits on our surface tokens: the device tree, transcripts and terminals | Settled | It matches the desktop and the chosen theme. `tectrList()` hides the system background and sets our text color |
| Forms, settings and sheets are stock SwiftUI: default `Form` and `List` styles, system fonts, text colors and backgrounds, standard rows and the system `PasteButton`. Only the tint comes from the theme | Proposed | They're chrome, and Apple's own components are what makes them feel native. Our dark surfaces are too close together to show grouped cards, and a sheet only gets its glass with the system background. `tectrTheme()` sets no font or text color for this reason |
| Home is the desktop's sidebar: a flat plain list of device rows with settings and add buttons, workspace rows with a button for a new topic, and topics indented under them, with no title, paths or separators. A topic is its status icon and name, with no words or tint for its state | Settled | One model of the tree on every client, and it's dense enough to see everything at once |
| New topic is its own screen in the second column, not a sheet, built around the first prompt: workspace and where to work as small menus above it, the agent's provider, model, effort and mode below, and Start. No name field, and it starts in the repo root | Settled | Same as the desktop: a topic starts with what the agent should do, and takes its first tab's title |
| Home's navigation bar holds the sidebar's foot, Settings on the left and the menu of what isn't about one topic on the right, and the bottom bar holds search. Search finds topics and actions, and every action is also in a menu | Proposed | The bottom is where iOS 26 puts search. The bar stays because hiding it made a short pull at the top snap back and shifted the screen by its height on every push and pop, so it holds controls instead of sitting empty |
| The topic's title menu switches tabs and opens new ones. The toolbar menu holds what the desktop's tab bar menu does, plus the shown tab's own actions | Proposed | One tab at a time, with the switcher where iOS puts it |
| A request takes the message box's place, on the same glass, until it's answered. Nothing opens by itself or covers the transcript | Settled | It doesn't block: you can still read and scroll the transcript and switch tabs while deciding, and the box comes back once nothing is waiting |
| The composer is glass at the bottom. At rest it's a one-line pill with +, the text and Stop while the agent works. Focus, text or images open it into a card: the text above +, the agent's model, effort and mode, and one button that's Send or Stop, shown only when it does something. + opens our own glass panel of Camera, Photos and Paste, with large round icons, and closes the keyboard | Proposed | The same parts as the desktop's message box, small while you read and roomy while you write. Pickers opened while the keyboard moved were closed again straight away, and so were ones presented from inside the bottom bar, so the panel and pickers belong to the screen |
| Terminals take input through the keyboard, with SwiftTerm's bar above it for Esc, Tab, Ctrl and arrows | Proposed | iOS keyboards lack those keys. Its own bar comes with the terminal and does what ours would |
| Toasts are a glass capsule at the top | Proposed | Clear of the composer and the home indicator |
| Settings is a sheet: devices, each with the daemon's own settings, then this app's appearance, conversation, terminal and notifications | Proposed | Device settings are the daemon's, so they match the desktop exactly. App settings use the desktop's names where the setting is the same |

## Color

| Decision | Status | Why |
|---|---|---|
| Light mode maps the same roles to new values rather than inverting dark | Proposed | Elevation works differently: dark surfaces get lighter as they rise, while light mode uses white panels on a faint gray base |
| `surface.overlay` is separate from `surface.raised` | Proposed | They match in dark. In light, a sheet is white while a raised block is gray |
| Purple stays out of surfaces in both modes, with the same `accent.solid` in both | Proposed | This is the brand signature, and it extends the near-black direction the design started from |
| `status.waiting` is a dark amber in light mode | Proposed | Bright amber is unreadable on white. Bright amber remains in the light tints so rows still read as warm |
| Amber and red never appear in syntax colors | Proposed | They mean "waiting" and "failed" |
| Text pairs meet WCAG AA (4.5:1), enforced by a test | Proposed | The old dark tertiary text (`#7c7a89`) failed on raised surfaces and controls, so it moved to `#8a8896`. It still fails on `status.waiting-tint-strong`, so the spec bans that pair |
| Other themes keep their published colors, including surfaces, accents, and amber or red in syntax | Proposed | Someone choosing Gruvbox wants Gruvbox, even though it colors keywords red |
| The 16 ANSI terminal colors are `terminal.*` tokens worked out from colors every theme has: red, green and yellow from the status colors, blue, magenta and cyan from syntax, and the bright ones leaning toward the text color. A theme can set them itself | Proposed | Terminals then match each theme without every theme listing 16 more colors. In light themes black is the text color and white a light surface, because that's how programs use them. They reach 3:1 on the main pane, enforced with the other readability checks |
| Other themes still have to be readable: text and status colors reach AA, and syntax colors reach 3:1 | Proposed | Many published palettes fall short, Solarized and Catppuccin Latte most of all. `themes.toml` moves a color only as far as it has to and keeps the published one in a comment. A test in `crates/settings` enforces this, more loosely for syntax because that's what makes a theme recognizable. Themes people write themselves aren't checked |

## Typography

| Decision | Status | Why |
|---|---|---|
| Inter on desktop, SF on iOS | Proposed | SF gives Dynamic Type and a native feel, and the two are close enough to read as one voice |
| Geist Mono for code on both | Proposed | The shared signature, since this is an app about code |
| iOS roles map to Dynamic Type text styles, with code scaling relative to one | Proposed | Text respects the user's size setting. See `design/tokens/scale.ios.tokens.json` |
| Everything in an agent's message is one size, including headings and code | Settled | Headings stand out by weight and a gray `#` marker instead of a larger size. That's at the default sizes: text and code sizes are separate settings on desktop, and code in a message follows the code size |
| Rows, controls and icons grow with the text size on desktop | Proposed | Larger text in rows of a fixed height would clip. Density is a separate setting that scales rows and spacing |

## Component rules

Each component in `design/spec/components.md` is built separately per platform, and these native equivalents are the starting point. (Proposed; the layouts aren't settled.)

| Desktop | iOS |
|---|---|
| Sidebar tree | `NavigationStack` and `List` |
| A submenu | A nested system menu |
| An inline list that expands in place, like archived topics | A disclosure section in the `List` |
| Menu on a button or a right click | System context menu |
| Creation sheet | `.sheet` with detents |
| Tab strip and split | One tab at a time, switched from the title menu |

## Repository

Proposed, extending the layout in `architecture.md`.

```
design/
├── tokens/        # source of truth, build script, tests
│   └── generated/ # tokens.css and preview data, committed
├── icons/         # status icons, one color, cut-outs instead of inner colors. Other icons are Lucide
├── logo/          # mark, name, app icons, favicons, and the build that draws them
├── spec/          # component anatomy and wording
├── fixtures/      # the same fake state for both apps
├── preview/       # one page showing everything in both modes
└── mockups/       # earlier explorations, kept for reference
apps/dsk/src/
└── ui/            # base styles, then components
apps/ios/
├── TectrDesign/   # Swift package: generated tokens + icons, fonts, theme, then components
└── TectrCore/     # planned Rust wrapper
```

- `TectrDesign` doesn't depend on `TectrCore`, so SwiftUI previews don't need the slow xcframework build.
- App code never contains raw colors. `design/tokens/tokens.test.mjs` enforces this.
- Both apps render `design/fixtures/`, and their screenshots are reviewed side by side. Pixel diffs between platforms are pointless, because the apps should differ.

## Not done yet

- **Components:** both apps have the tokens, fonts, and root theme. Desktop has first versions of `StatusIcon`, `DeviceHeader`, `WorkspaceRow`, `TopicRow`, `RequestCard`, `ActivityLine`, `NewTab`, `Sheet`, `Button`, `Kbd`, `Sidebar`, `TabBar`, `Menu` with submenus, and `Toast`, without the folded states. iOS has first versions of `StatusIcon`, `DeviceHeader`, `TopicRow`, `RequestCard`, `ActivityLine`, `ToolCallRow`, `DiffHunk` and `ThemeSwatch` in `TectrDesign`, and every screen working against the engine.
- **Automated token check:** nothing runs `mise run tokens:test` or the package tests in CI yet.

## Open questions

- **Terminal colors:** the ANSI palette for both modes isn't defined.
- **Increase Contrast and Reduce Transparency:** no token variants exist yet.
