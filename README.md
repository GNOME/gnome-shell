# lnome

GNOME's look and feel on a faster, lighter base: a Rust compositor (a fork of
[niri](https://github.com/YaLTeR/niri)), an auto-hiding side dock, floating status widgets in
place of the top bar, and a settings app with more controls than GNOME Settings. Every optional
part can be turned off, and the settings app shows what each one costs.

**Status:** planning. See [`lnome-plan/parity-checklist.md`](lnome-plan/parity-checklist.md)
for everything GNOME does and what lnome keeps, rewrites or drops.

## Layout

- `assets/gnome/`: assets kept from gnome-shell (theme SCSS, symbolic icons, sounds,
  on-screen keyboard layouts, D-Bus interface definitions, keybinding lists for GNOME Settings'
  Keyboard page, default dock apps).
- `lnome-plan/`: planning documents.

## Origin

This repository started as a fork of gnome-shell. Its code was removed in favour of a rewrite; the
last gnome-shell commit is `5c382391a` ("workspace: Check the right field before tracking the
work area"). gnome-shell is GPL-2.0-or-later (see `COPYING`). niri is GPL-3.0-or-later, so lnome as
a whole will be GPL-3.0-or-later once niri's code is brought in.
