# Debian 12 workarounds (undo when migrating)

Everything lnome does only because the dev machine runs Debian 12 (bookworm), with how to undo it
on a newer system. Add an entry every time a new workaround goes in.

| # | Date | What | Where | Why | Undo on a newer distro |
|---|---|---|---|---|---|
| 1 | 2026-12-07 | `pw_version_supports_cursor_metadata()` parses `pw_get_library_version()` instead of calling `pw_check_library_version()` | `src/screencasting/pw_utils.rs` (marked `lnome:`) | Debian 12 ships PipeWire 0.3.65, whose headers lack `pw_check_library_version`, so niri doesn't compile | Restore upstream's `unsafe { pw_check_library_version(1, 4, 8) }` and the import (or just take upstream's version of the function on the next niri merge) |
| 2 | 2026-12-07 | `libdisplay-info-dev` installed from **bookworm-backports** (0.2.0) | system packages | bookworm's own version (0.1.1) is too old for niri | Install the distro's regular package |
| 3 | 2026-12-07 | niri merged without Git LFS; `docs/wiki/img/*.png` are LFS pointer text, not images | `docs/wiki/img/` | `git-lfs` not installed | `sudo apt install git-lfs && git lfs pull` (not really Debian-specific) |
| 4 | 2026-12-07 | lnome is tested as a window inside the **X11** GNOME 43 session, not as its own session | — | system GNOME 43 is too old to bother switching; avoids risking the login screen | Install a proper `lnome.desktop` Wayland session and log into it |
