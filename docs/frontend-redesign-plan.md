# Frontend redesign plan

Implemented in the local Leptos preview. The dashboard, PIN dialog, and member workspace share the same evergreen accents, locally served DM Sans, and labeled Lucide icons.

## Goal

Give BPM Appellete a polished file workspace where members can find their folder, unlock it, and see **Upload** and **Download** immediately. Use the existing Leptos app and local preview on D: to build and test the redesign.

## Visual direction

Use a warm neutral page, a white document list, and a deep evergreen folder header. Give the active member name the strongest visual weight. Align titles and file names to the left, with subtle row dividers and consistent spacing.

| Role | Color |
| --- | --- |
| Page | `#F4F6F3` |
| Surface | `#FFFFFF` |
| Text | `#202D29` |
| Secondary text | `#53645D` |
| Divider | `#D9E1DC` |
| Folder header and primary action | `#174F40` |

Use DM Sans for page titles, labels, and file names, with a system sans-serif fallback. Use a clear type hierarchy around 30 px for desktop page titles, 15 px for file names and actions, and 13 px for metadata. Serve the font locally and include its license. [DM Sans license](https://github.com/google/fonts/blob/main/ofl/dmsans/OFL.txt)

Use a consistent set of Lucide outline icons for folders, search, lock, upload, download, and file management. Keep visible text on primary actions and give icon-only controls an accessible name. Include the upstream notices with the icons used in the app. [Lucide license](https://lucide.dev/license)

## Screens and navigation

1. **Team dashboard.** Put **Search folders** beside the heading on desktop and directly below it on mobile. Use two columns of full-width folder rows on desktop and a single column on mobile. Each row shows a folder icon and member name. Search continues to ignore casing and extra spaces.
2. **PIN dialog.** Name the selected folder above the masked numeric field. Keep the starter PIN and six-digit setup steps clear. Place instructions and errors beside the input, with visible keyboard focus and a clear **Cancel** action.
3. **Member workspace.** Show the active member name and **Lock folder** in the header. Put **Upload** above the file list and keep **Download** visible on each row. Show file name, size, and date modified in aligned columns on wide screens. Stack metadata and actions under the name on phones. Put **Rename**, **Replace**, **Move to Trash**, and **Download original ZIP** where applicable under **Manage**.
4. **Transfers and Trash.** Show the active count near **Documents** and place **Trash** beside it as a labeled view within the current folder. Show progress near the file list. Keep **Resume**, **Cancel upload**, and **Restore** visible when those actions apply.

```text
Team folders                              [Search folders]
[Folder] Carl Nathaniel Onang              [Folder] Arian Rashmil Santiago
[Folder] John Edward Bearneza              [Folder] Arjun Deloterio

Carl Nathaniel Onang                                      [Lock folder]
Documents    Trash    1 / 1000                             [Upload]
Name                              Size    Date modified    Actions
Team notes.zip                    24 KB   Today            Download  Manage
```

## Build order

1. Define the shared colors, type, spacing, buttons, focus states, and icon styles in the existing frontend.
2. Update the dashboard and native PIN dialog in `frontend/ui/src/lib.rs`.
3. Update the workspace layout and responsive document rows in `frontend/ui/src/workspace.rs`. Reuse the existing routes, folder sessions, and file actions.
4. Review the desktop and phone layouts in the browser. Adjust the shared styles in `frontend/style.css` based on how members scan and use the screens.

## Acceptance checks

- The dashboard lists all team folders and search works across casing and extra spaces. The PIN dialog works with keyboard and touch, including leading zeros and recovery from an incorrect PIN.
- The member workspace shows only the unlocked folder. **Lock folder** ends its session and returns to the dashboard. File names and counts stay inside the unlocked workspace.
- Upload, progress, resume, download, rename, replace, Trash, and restore are easy to find. ZIP download and **Download original ZIP** work through their expected actions.
- At desktop and phone widths, names and controls fit without horizontal scrolling. Verify visible focus, readable contrast, accessible icon labels, and reduced motion.
- Run `cargo fmt --all --check`, `cargo test -p backend`, and `cargo leptos build`. Verify the affected browser flows on the local preview before updating the project guide.

## Local verification

- Chrome verified the ten-folder directory, case- and space-insensitive search, visible keyboard focus, and the complete starter PIN and six-digit setup flow. An incorrect PIN kept the folder closed, Escape returned focus to the selected folder, and leading zeros worked on a later unlock. **Lock folder** returned to the directory and ended access through the session.
- At widths from 320 to 1280 px, document names and menus stayed within the page. Download and Manage fit side by side. A phone-sized viewport verified touch controls and the reduced-motion setting.
- Disk-backed browser checks covered file selection, drag and drop, progress, rename, Trash and restore. An interrupted replacement resumed only its unfinished part and kept the current file downloadable until the replacement was published.
- Extracting the regular ZIP download showed the current modified date. The original download matched the uploaded archive and kept its saved modified date on extraction.
- Rust formatting, the three backend tests, and the combined Leptos and Axum build passed.
