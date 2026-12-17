# Workspace UI audit

Baseline `e547ded` was reviewed in the running Linux desktop app using a local JSON endpoint and a nested collection.

| Observation | Workspace revision |
|---|---|
| At 720 × 480, the side-by-side layout clipped Docs and response actions. | The workspace stacks automatically below 1080 pixels. Request tabs have an overflow menu and response save actions remain in a dedicated menu. |
| A long request name had no persistent selection marker in the sidebar. | The open collection request is highlighted using its collection and request IDs. Sidebar rows and tabs expose the full name on hover. |
| Environment editing, theme, layout and bulk export each occupied a toolbar slot. | The environment selector stays visible. Editing, export, layout and theme share the Workspace menu. |
| The success timing view gave skipped DNS and TLS phases a success checkmark. | Skipped, reused and unmeasured stages use neutral indicators. The response summary also exposes the MIME type. |

The line-based Params and Headers editors and the existing search and collection behavior are outside this workspace revision. The keyboard command palette and a native Windows/macOS visual review remain follow-up work.
