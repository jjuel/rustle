# rustle

A distraction-resistant Rust docs and crate discovery TUI.

Philosophy: the internet is for discovery; reading should happen locally.

## Current MVP

- Discovery search over crates.io from the terminal
- Expands intent queries like `terminal ui` into ecosystem-aware searches like `ratatui`, `crossterm`, and `termion`
- Merges and ranks crate results with match/download/docs signals
- Detect local rustdoc indexes from:
  - `./target/doc/index.html`
  - `~/.rustup/toolchains/*/share/doc/rust/html/index.html`
- Switch between crate discovery and local docs with `Tab`

## Run

```bash
cargo run
```

## Keys

- Search focus: type to edit the query, including `q`
- Search focus: `Enter` searches crates.io/discovery aliases, then focuses results
- `Tab`: switch between search box and results pane
- Results focus: `Enter` or `o` opens selected crate docs in the TUI
- Results focus: `d` fetches selected crate detail
- Results focus: `l` switches to local docs
- Results focus: `/` returns to search box
- Local docs: `c` returns to crate results
- Docs view: `/` starts find-in-docs
- Docs find: type a term, `Enter` keeps the search, `Esc` cancels find mode
- Docs view: `n` / `N` jumps to next/previous match; matches are highlighted, with the current match highlighted differently
- Opening crate docs tries `./target/doc` first; if the crate is a dependency of the current project, Rustle runs `cargo doc` in the project; otherwise it tries/generates Rustle's local docs cache
- While `cargo doc` runs, the footer shows a spinner and the latest Cargo status line
- `↑` / `↓`: move selection, or scroll docs when viewing docs
- Search focus: `Esc` leaves the search box
- `Esc`: leave docs view, or quit outside search/docs view
- `q`: quit outside search focus

Rustle also shows the current mode's keybinds in a bottom bar.

## Next slices

1. Parse rustdoc `search-index.js` for offline symbol search.
2. Add a confirmation/prompt before generating large doc caches.
3. Move discovery aliases into a user-editable config file.
4. Add dependency/version/features panels for selected crates.
