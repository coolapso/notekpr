# crates/web: rules

Rules for changing the web client (Leptos → wasm32). They come on top of the
root [AGENTS.md](../../AGENTS.md), whose hard rules hold here too; breaking
one of these is a bug, even if everything compiles and tests pass. The
editor's own rules (its DOM text, transactions, borrowing its state) are in
[crates/editor/AGENTS.md](../editor/AGENTS.md): read them too before
touching the editor or how the app drives it.

- The app state (`state::Core`) is taken only at *edges* — event handlers,
  socket messages, timers, each step of an async task (between `await`s),
  views — with `state::step(|c| …)`. Everything else receives it as
  `c: &mut Core` / `c: &Core`, so it can't be taken twice. Don't add
  functions that take the state on their own; give them a `c` parameter.
  Calling `step` while the state is taken panics, naming both places.
- The editor and DOM calls that may fire events run at edges, outside
  `step` (e.g. `after_apply` pushes received text into the editor after the
  step that applied it). Code holding `c` that needs edge work done (e.g.
  `navigate`) queues it with `state::after_step`.
- Ask in the app's own dialog, never the browser's (`window.confirm`,
  `prompt`, `alert`): `ask::confirm(…)` / `ask::input(…)` (`crate::ask`),
  awaited — from a `spawn_local` task in an event handler, never holding
  the state. A question that deletes or takes something away is
  `.danger()`: its Cancel has the focus, so Enter cancels.
- Leptos 0.8: share values between several closures with `StoredValue` or
  `Memo` instead of cloning chains; `impl IntoView` returns sometimes need
  `+ use<>`.
- Don't use `<For>` for lists whose items change places: tachys 0.2's keyed
  diff can leave an item in the wrong place when items move and others appear
  or go in the same update. Render such lists with `collect_view` (as the file
  tree does). Leptos also delegates events, so `current_target()` isn't the
  element with the handler: find it with `closest`.
- `Ctrl+K` inside the editor inserts a link; the quick switcher opens from
  the sidebar search button (relevant for browser tests).
