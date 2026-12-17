# Oxide design principles

- Give the request URL and Send action priority. Keep environment and workspace actions nearby without crowding the request bar.
- Make the current location visible in both the collection tree and tab strip. Long names should stay available on demand.
- Keep the workspace usable at 720 × 480. Stack the panes when space is limited and put secondary actions in menus with descriptive labels.
- Use orange for primary actions, focus and selection. HTTP methods and outcomes keep their own colors and readable text labels.
- Separate measured values, skipped phases and reused connections in diagnostics. Use the existing HTTP engine as the source of truth.
- Keep native controls and virtualized rendering for large collections and response bodies. Review both themes and keyboard interaction in the running app.
