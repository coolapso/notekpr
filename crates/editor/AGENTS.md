# crates/editor: rules

Rules for changing the live-preview Markdown editor (its model and its DOM
view; the web client embeds it). They come on top of the root
[AGENTS.md](../../AGENTS.md), whose hard rules hold here too, and of the web
client's [crates/web/AGENTS.md](../web/AGENTS.md); breaking one of these is a
bug, even if everything compiles and tests pass.

- The editor's DOM text must always equal the Markdown source (caret mapping
  depends on it): the editor element holds one `div.ln` per line and
  nothing else. Style with classes; hide syntax with CSS (`.mk`); anything
  that isn't source text must be `contenteditable="false"` with `data-w`.
  Tables are laid out with CSS `display: table-row/table-cell`, not widgets.
- Editor changes go through transactions (`crates/editor/src/state.rs`):
  build one in a command, dispatch it; the view re-renders only the lines it
  replaced or whose block changed. Never re-render everything per keystroke.
- Editor borrow rules (`crates/editor/src/view/mod.rs`): the state is only
  borrowed inside `Editor::model(|st| …)`, whose closure is `'static` — it
  computes, DOM and host calls happen after it returns. Every entry point is
  an operation; calls made during one (from host callbacks) are queued and
  events fired by our own DOM calls are deferred. No DOM changes while an
  IME composition is open: remote text and refreshes wait for its end.
