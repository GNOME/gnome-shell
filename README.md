# lnome

GNOME's look and feel on a faster, lighter base: a Rust compositor (a fork of
[niri](https://github.com/niri-wm/niri)), an auto-hiding side dock, floating status widgets in
place of the top bar, and a settings app with more controls than GNOME Settings. Every optional
part can be turned off, and the settings app shows what each one costs.

**Status:** planning. See [`lnome-plan/parity-checklist.md`](lnome-plan/parity-checklist.md)
for everything GNOME does and what lnome keeps, rewrites or drops.

## Layout

- `assets/gnome/`: assets kept from gnome-shell (theme SCSS, symbolic icons, sounds,
  on-screen keyboard layouts, D-Bus interface definitions, keybinding lists for GNOME Settings'
  Keyboard page, default dock apps).
- `lnome-plan/`: planning documents.
- `resources/lnome-config.kdl`: lnome's built-in default config, written to
  `~/.config/lnome/config.kdl` on first start (niri's original stays in `resources/default-config.kdl`).
- Everything else (`src/`, `niri-config/`, `niri-ipc/`, `niri-visual-tests/`, `resources/`,
  `docs/`): the niri compositor, merged with its full history from release `v26.04`. niri's own
  documentation is in `docs/wiki/` and at <https://niri-wm.github.io/niri/>.

## Origin

This repository started as a fork of gnome-shell. Its code was removed in favour of a rewrite; the
last gnome-shell commit is `5c382391a` ("workspace: Check the right field before tracking the
work area"). The compositor is niri (<https://github.com/niri-wm/niri>, GPL-3.0-or-later, see `LICENSE`),
merged at `v26.04` so upstream fixes can keep being merged. The assets kept from gnome-shell are
GPL-2.0-or-later (see `COPYING`). lnome as a whole is GPL-3.0-or-later.
