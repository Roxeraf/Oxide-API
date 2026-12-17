# Oxide design system

The workspace palette and dimensions live in `crates/oxide-app/src/style.rs`. GPUI Kit uses the same palette for menus, inputs, selection, focus and the existing syntax editor.

| Role | Dark | Light |
|---|---|---|
| Window | `#101113` | `#F5F5F3` |
| Sidebar | `#141518` | `#ECEDEA` |
| Editor | `#191B1F` | `#FCFCFA` |
| Toolbar and popovers | `#202227` | `#FFFFFF` |
| Main text | `#F1F2F4` | `#222620` |
| Secondary text | `#A0A5AF` | `#575E55` |
| Primary background | `#F28C38` | `#F28C38` |
| Focus and selection marker | `#F28C38` | `#9E460C` |

The toolbar, request tabs and sidebar rows are 44, 36 and 28 pixels high. Controls use 4-pixel corners, with an 8-pixel radius for dialogs. The workspace uses the platform UI font and the existing native monospace fallbacks. Icons come from the already bundled GPUI Kit assets.

The Send and branding surfaces use dark ink on orange. Dark-theme secondary text stays above 4.5:1 on the editor surface. Status and method labels convey meaning in text as well as color. The active request uses both a marker and stronger text. Focused controls retain the framework's keyboard focus ring.
