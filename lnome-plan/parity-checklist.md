# lnome — parity checklist (don't forget anything)

Everything GNOME does for you today, so lnome can decide **keep / replace / drop** for each item
on purpose instead of by accident. Built from the GNOME Settings 43 panels installed on this machine,
the gsettings schemas, and what gnome-shell / gnome-settings-daemon do without a settings page.

Legend (as answered by the owner):
- `[ ]` not decided yet
- `[x]` keep / want it — use the existing GNOME or freedesktop piece where one works without mutter; where none exists, it's a feature we build
- `[r]` reimplement in lnome
- `[r/x]` keep vanilla, **rewrite only if** the performance gain is worth it (or small gains add up and the rewrite is easy), **or** if vanilla is hard to port to the new compositor
- `[d]` drop on purpose

See section D for the items marked `[x]` that cannot simply be kept once mutter is gone.

---

## A. Settings app — every GNOME Settings panel

*Status 2026-12-08:* **lnome Settings** v1 = `lnome-settings/` (C23 + GTK4, no Rust/Python). Source of truth
`~/.config/lnome/settings.ini`; it generates `~/.config/lnome/settings.kdl`, which config.kdl includes **last**
(`include optional=true "settings.kdl"`), and checks it with `niri validate` (banner on errors). One options table
(`settings.c`) drives both the rows and the KDL. Pages: Appearance (dark style, text size, wallpaper), Windows (focus
ring, border, colours, **fill behind transparent windows — off by default, fixes FHI transparency**, corner radius,
shadows, gaps, focus-follows-mouse), Animations (on/off, speed), Dock, Top Bar, Lock & Idle (swayidle is started as
`lnome-settings --run-idle` with these times), and links to GNOME Settings panels. lnome-shell reads the dock/top-bar
keys and reloads on change (`lnome-shell/src/settings.rs`). Runs resident (`--service`, started at login, window hidden on close; cairo renderer — GL on NVIDIA stalls hidden windows) so it opens in ~0.1 s. Still to do: per-app rules, keyboard shortcuts page,
dock side/size, the cost view.

### Connectivity
- [x] **Wi-Fi** — scan/connect, hidden networks, saved networks (forget), hotspot, QR share, per-network details (IP, DNS, MAC randomisation, metered)
- [x] **Network** — wired, VPN (WireGuard/OpenVPN import), proxy (manual/auto/PAC)
- [x] **Airplane mode** (rfkill: wifi + bluetooth + WWAN together)
- [x] **Bluetooth** — on/off, pair, PIN dialog, forget, device battery levels, file send
- [x] **Mobile broadband / WWAN** — SIM PIN, APN, data toggle (laptops with modems only)

### Devices
- [r] **Displays** — arrangement, primary, resolution, refresh rate, scale (incl. fractional), orientation, mirror/join, VRR, "keep changes?" 15s revert dialog
  - *Status 2026-12-08:* GNOME Settings → Displays works through niri's `org.gnome.Mutter.DisplayConfig`. "Keep Changes"
    (method 2) now saves to `~/.config/lnome/monitors.xml` (mutter format); lnome-shell applies that file, then GNOME's
    own `~/.config/monitors.xml`, at login and on hotplug (matched by model + serial; `--monitor-plan` = dry run,
    `LNOME_MONITOR_LAYOUT=0` = off). Main display ("primary"): from the saved layout,
    else the laptop panel; Settings shows and changes it (saved as `<primary>`); the dock and top bar live on it and move
    when it changes (lnome-shell watches `~/.config/lnome/`). Shared parsing: `lnome-monitors/` crate.
    Still missing: mirroring, disabled monitors in saved layouts, night light.
- [r] **Night Light** — on/off, sunset-sunrise or manual schedule, temperature
- [x] **Sound** — output/input device, volume, balance, input level meter, alert sound + volume, **per-app volume**, test speakers, over-amplification
- [x] **Power** — power profile (power-profiles-daemon), dim screen, blank screen delay, auto suspend (AC/battery), power button action, show battery %, (newer GNOME: battery charge limit)
- [r] **Mouse & Touchpad** — speed, acceleration profile, natural scroll, primary button, tap-to-click, two-finger / edge scroll, disable while typing, test area
- [x] **Keyboard** — input sources (add/remove/order), per-window vs global layout, switch shortcut, compose key, alternate characters key, **all keyboard shortcuts + custom shortcuts**, repeat rate/delay
- [x] **Printers** — add (CUPS, IPP everywhere), queue, default printer, options
- [x] **Removable Media** — autorun per media type (photos, music, software…), "never prompt"
- [x] **Color** — ICC profiles per display/printer, calibration
- [x] **Wacom / tablets** — area mapping, pen buttons, pressure (skip unless you own one?)
- [x] **Thunderbolt** — device authorization (boltd)

### Appearance & behaviour
- [r] **Appearance** — light/dark style, accent colour (newer GNOME), wallpaper (light + dark variants)
- [r] **Multitasking** — hot corner, active screen edges (tiling), fixed vs dynamic workspaces + count, workspaces on primary only vs all displays, Alt+Tab current workspace only
- [r] **Notifications** — Do Not Disturb, lock-screen notifications, per-app on/off/banners/lock-screen
- [ ] **Search** — providers on/off and order, search locations
- [r/x] **Applications** — per-app permissions (Flatpak: background, notifications, camera, files…), default handlers for links/file types, storage/cache clearing, "autostart" visibility
- [r/x] **Default Apps** — web, mail, calendar, music, video, photos (**files → FHI**, **terminal → FHI**)

### Privacy & security
- [r] **Screen lock** — auto lock, lock delay, blank screen delay, show notifications on lock screen
- [ ] **Location services** — on/off + per-app
- [r] **Camera / Microphone** — on/off + per-app
- [d] **File history & trash** — remember recent files + duration, auto-empty trash/temp after N days
- [d] **Diagnostics** — problem reporting
- [x] **Firmware / device security** — HSI report (fwupd), Secure Boot status
- [x] **USB protection** (usbguard-ish, newer GNOME)

### Accounts & sharing
- [x] **Users** — add/remove, admin toggle, password, avatar, autologin, fingerprint enrol, parental controls
- [d] **Online Accounts** — Google/Nextcloud/Microsoft (feeds GNOME Calendar/Files) — maybe drop
- [ ] **Sharing** — device name, file sharing, media sharing, remote desktop (RDP), remote login (SSH)

### System
- [x] **Region & Language** — UI language, formats (date/number/currency), install languages
- [x] **Date & Time** — auto time (NTP), auto timezone, timezone picker, 24h/AM-PM, clock shows weekday/seconds/date
- [x] **Accessibility** — high contrast, large text, cursor size, reduce animations, screen reader (Orca), visual alerts, on-screen keyboard, repeat keys, cursor blink, sticky/slow/bounce keys, mouse keys, locate pointer (Ctrl), click assist, double-click delay, **zoom/magnifier**
- [x] **About** — device name, hardware (CPU/GPU/RAM/disk), OS version, windowing system, system details copy
- [x] **Usage** — disk usage / storage
- [ ] **Software updates** — link to distro updater (GNOME Software is dropped)

### lnome-only extras (the "MORE controls")
- [r] Dock: side, size, auto-hide delay/reveal distance, pinned apps, show running indicators
  - *Status 2026-12-08:* v1 in `lnome-shell/` — left side, auto-hide (2 px edge strip, 350 ms hide delay), pinned apps
    in `~/.config/lnome/dock-pinned` (imported from GNOME favourites), running dots, click = launch/focus/cycle,
    middle = new instance, right = menu (windows, New Window, Pin/Unpin, Close), `LNOME_DOCK_AUTOHIDE=0` = always shown.
    Still to do: settings for side/size/delays, drag to reorder, tooltips with app names, glass.
- [r] App grid ("Show Apps")
  - *Status 2026-12-08:* v2 in `lnome-shell/src/appgrid.rs` — full-screen overlay on Super+D / Super+A and the dock's
    ⋮⋮⋮ button (`lnome-shell --toggle-apps`). GNOME layout: pages of 24 with dots, page order from
    `org.gnome.shell app-picker-layout`, folders from `org.gnome.desktop.app-folders` (3×3 preview, opens as a panel),
    new apps appended alphabetically. Type to search, arrows/Enter/PgUp/PgDn, wheel or swipe = page, Esc. Hides what
    GNOME hides (OnlyShowIn/NotShowIn/TryExec) and same-name duplicates (Flatpak + .deb). Icons/names prepared on a
    worker thread; hover repaints only the changed cells (`LNOME_GRID_DEMO` for test screenshots).
    Still to do: drag to reorder / make folders (and save back to GNOME's keys), drag to dock, page slide animation, glass.
- [r] Status area: which stats show (CPU, RAM, GPU, temp, net), refresh rate, position
- [r] Theme engine: accent, radius, fonts, opacity, glass strength/blur radius/tint, per-surface glass on/off
- [r] Animations: speed slider, per-animation off
- [r] Workspaces: count, wrap-around, switch animation
- [r] Screen recorder defaults (see section C)
- [r] Startup apps (GNOME hides this in Tweaks)
- [ ] Window buttons (min/max/close) layout, title bar double-click action, focus mode (click/hover)

---

## B. Things the shell / daemons do with **no settings page** (the easy ones to forget)

### Session & power
- [x] Power menu: **shutdown, reboot, logout, lock, suspend** (+ hibernate if available) — logind D-Bus
  - *Status 2026-12-08 (v2):* **Quick settings** (`lnome-shell/src/quick.rs`): clicking the top-right pill grows
    it into the panel (the pill stays as the header, so nothing is shown twice; clicking the header closes it,
    the layout segment still switches layouts). Animated open/close, hover, toggles, submenus, sliders.
    Volume slider (continuous, mute button, sound-output submenu when there are several sinks) and brightness;
    tiles Wi-Fi (network list + password entry), Bluetooth (paired devices, connect/disconnect), Airplane, Dark
    Style, Power Mode (submenu), Do Not Disturb (mako mode); Settings / Lock / Power (submenu: Suspend,
    Restart…, Power Off…, Log Out…, second click within 6 s confirms). State comes from D-Bus/sysfs on a
    worker thread (≈50 ms), cached, so opening is instant; slider commands are coalesced.
    `lnome-shell --toggle-quick [wifi|bluetooth|output|profile|power]` for tests.
    v2.1: a click only acts if press and release hit the same control (the opening click no longer closes it);
    sliders keep the grab offset; the panel is paced by a 16 ms timer, because niri sends layer-shell popups
    frame callbacks only about once a second.
  - *Status 2026-12-08:* **Top bar content** is configurable in lnome Settings → Top Bar: time (24h/12h,
    seconds), date (on/off, 8 formats incl. numeric/ISO/US/"weekday"/"day month"), and per segment of the status
    pill: layout, volume (+%), network (+name), battery (+%, +time left), CPU %, RAM %, disk % of / (off by
    default; sampled every 2 s, disk every 30 s, fixed width so the pill doesn't jiggle).
    Crash fix: the SHM pool rounds buffers up to 64 bytes, so copies into it now copy only the image (an odd
    pill width crashed the shell; same latent bug fixed in the lock screen). `resources/lnome-shell-run` (started
    by niri) restarts the shell after a crash with default settings (`LNOME_SHELL_SAFE=1`) until settings.ini
    changes; gives up after 5 crashes a minute.
    To do: niri sends layer-shell popups frame callbacks only ~1/s (worked around in the shell; fix in niri).
    Still to do: hidden/enterprise Wi-Fi (goes to GNOME Settings), Bluetooth pairing, hibernate,
    inhibitor dialog, keyboard navigation of the tiles, the Wi-Fi password is briefly on nmcli's command line.
- [x] "Apps are blocking logout" inhibitor dialog + 60s countdown — *2026-12-08:* `lnome-dialogs` owns
  `org.gnome.SessionManager` (Inhibit/Uninhibit/IsInhibited/GetInhibitors, inhibitor objects, RegisterClient stub,
  Logout/Reboot/Shutdown, so GTK apps, the portals and `gnome-session-quit` work). Log Out / Restart / Power Off
  (quick settings → Power, `lnome-dialogs --end-session …`): 60 s countdown; while apps hold logout inhibitors
  (and, for Restart/Power Off, logind "block" shutdown inhibitors) it lists them (icon, name, reason), stops the
  countdown and offers "… Anyway"; the countdown resumes when they finish. Inhibitors vanish with their app.
  To do: idle (8) / suspend (4) inhibitors aren't passed on to swayidle yet.
- [r] **Lock screen** — `ext-session-lock-v1`, password + fingerprint, survives shell crash, shows on all monitors
  - Owner wants (2026-12-08): profile picture (AccountsService icon, as GNOME), one dot per typed character
    (character count), wallpaper behind, no keyboard-layout name.
  - *Status 2026-12-08:* v1 = `lnome-shell --lock` (`lnome-shell/src/lock.rs`, `pam.rs`), started by
    `resources/lnome-lock` (Super+L, swayidle; swaylock fallback if it can't start). ext-session-lock-v1, own
    process (a shell crash can't unlock), all monitors incl. hotplugged ones. Blurred+dimmed wallpaper, clock/date,
    AccountsService avatar (else ~/.face) cropped round, full name, field with one dot per character + the count,
    "Checking…", "Wrong password", Caps Lock warning. PAM via dlopen(libpam.so.0), service `lnome-lock` →
    `swaylock` → `login`. `--check-password` = dev check. `LNOME_LOCK_DEMO=<n>` / `LNOME_LOCK_SNAPSHOT=<png>` for tests.
    Still to do: fingerprint (fprintd), notifications on the lock screen, unlock animation, key repeat for Backspace.
- [r] Idle handling — dim → blank → lock → suspend (idle-inhibit for video players)
- [r] Lid close action, low battery warning, **critical battery action** (hibernate/shutdown)
- [r] Login manager — keep GDM or swap for a lighter greeter (greetd)?

### Dialogs the shell owns
- [x] **polkit authentication dialog** (sudo-style GUI prompts — without it many apps silently fail) —
  *2026-12-08:* `lnome-dialogs` is the polkit agent (replaces polkit-gnome): registers for the session over the
  system bus, runs polkit's setuid `polkit-agent-helper-1` (PAM; the password goes straight to its stdin), only
  accepts calls from polkitd. Avatar + name, admin picker when several users may authenticate, PAM info/error
  text (fingerprint prompts), retry on a wrong password.
- [r/x]  **Wi-Fi / VPN password prompt** (NetworkManager secret agent)
- [ ] **gnome-keyring unlock prompt** — still gcr-prompter (GTK3). lnome version needs `libgcr-3-dev`
  (the prompter protocol encrypts the secret; not worth re-implementing).
- [x] **SSH / git password prompt** (ssh-askpass) — *2026-12-08:* `lnome-askpass` (C/GTK4), set as
  `SSH_ASKPASS` in config.kdl (Debian's `/usr/bin/ssh-askpass` was KDE's ksshaskpass, which starts KDE Wallet
  and looks foreign). Plain-language prompts for key passphrases (+ "wrong passphrase"), login passwords, unknown
  host keys (fingerprint shown), agent confirm, security-key touch/PIN, git https username/password. Floating,
  centred, lnome look, blocked out of screenshots/screencasts. Shares its style with lnome-dialogs
  (`lnome-common/dialog-style.h`).
- [r/x] Bluetooth pairing PIN confirm
- [x] Display "keep these settings?" revert dialog
- [r/x] Screen-share picker (portal: which window/monitor to share in Discord/browser)
- [r] App "not responding — force quit / wait" dialog
- [r/x] Mounting: USB drive / phone plugged in notification, eject

### Everyday plumbing
- [r] **Notification daemon** (org.freedesktop.Notifications) + history
- [r] **OSD popups**: volume, brightness, keyboard backlight, mic mute, caps lock
- [x] Media keys: volume, brightness, play/pause/next (MPRIS), calculator, screenshot
- [r/x] Media controls widget (MPRIS: now playing)
- [r/x] Clipboard across Xwayland ↔ Wayland
- [ ] Input methods (IBus) for CJK etc. + candidate popup
- [d] Emoji picker (Super+. in GTK apps works on its own)
- [x] Alt+Tab switcher, Super key behaviour, window snapping/tiling
- [x] Display hotplug + per-monitor config persistence (monitors.xml equivalent)
- [x] Night light colour temperature (compositor gamma)
- [x] Cursor theme + size propagation to Xwayland
- [ ] XDG autostart (`~/.config/autostart`)
- [ ] xdg-desktop-portal backend: file chooser, screenshot, screencast, settings (dark mode/accent to apps), inhibit, background apps
- [ ] `org.freedesktop.FileManager1` ("Show in folder" from browsers/apps) → **FHI must answer this**
- [ ] `inode/directory` default handler → FHI
- [ ] Trash (gvfs `trash://`), network shares (smb/sftp via gvfs), thumbnails — decide what FHI covers
- [x] Housekeeping: low disk space warning, thumbnail cache cleanup
- [x/r] Automatic timezone (geoclue)

---

## C. Screenshot & screen recording (replaces GNOME tool + OBS for capture)

- [x/r] Screenshot: area / window / full screen, show pointer toggle, copy to clipboard + save, PrtSc shortcuts
- [x] Recording: area / window / monitor, show pointer, pause/resume, stop from status area
- [x] Audio: **system audio + mic**, separate tracks option, per-app audio (PipeWire)
- [x] Webcam overlay (corner, optional)
- [x] **Replay buffer** ("save last 30s" hotkey) — cheap with hardware encode, big OBS replacement
- [x] Container: **MKV default** (crash-safe; remux to MP4 on stop optional), MP4, WebM
- [x] Codec: **default = hardware H.264 (VA-API / NVENC)** → near-zero CPU; fallback x264 `ultrafast`; options HEVC, AV1, VP9, lossless
- [x] Bitrate / quality (CQP), FPS (30/60/native), resolution scale
- [x] Zero-copy path: compositor frame (dmabuf) → encoder directly, no CPU readback
- [x] Portal screencast backend so OBS/Discord/browsers still work
- [x] Out of scope (keep OBS for these): scenes, live streaming, filters

---

## D. Notes on the answers (2026-12-07)

### `[x]` items that are tied to mutter / gnome-shell (can't keep as-is)
These are "keep" in spirit, but the GNOME implementation lives inside mutter or gnome-shell, so the
new compositor must either provide it or speak the D-Bus API the GNOME piece expects.

| Item | Why it breaks without mutter | Plan |
|---|---|---|
| Keyboard panel (input sources, shortcuts) | mutter reads `org.gnome.desktop.input-sources` and `wm.keybindings` gsettings | compositor reads the **same gsettings keys** → vanilla panel keeps working |
| Media keys | gsd-media-keys asks gnome-shell to grab keys (`org.gnome.Shell.GrabAccelerator`) | compositor implements that D-Bus API **or** handles media keys itself (simpler, faster) |
| Accessibility | zoom, high contrast, sticky/slow/bounce keys, on-screen keyboard, locate pointer are inside shell/mutter; Orca needs AT-SPI | the panel's gsettings keep working; compositor implements zoom + key filters; on-screen keyboard is a separate client |
| Alt+Tab, Super key, snapping/tiling | these are compositor features | rebuilt in the compositor, GNOME behaviour as the reference |
| Display hotplug + per-monitor config | compositor feature | niri already has it; we store config in our own file |
| Night light temperature | mutter does the gamma ramp | compositor colour transform (cheap) |
| Cursor theme to Xwayland | compositor/Xwayland launcher | niri's Xwayland setup handles it |
| "Keep these settings?" revert dialog | shell-drawn | small dialog in lnome-settings |
| Power menu | shell-drawn, logind does the work | our menu → logind D-Bus |

Panels that only talk to system services (Wi-Fi, Network, Bluetooth, Sound, Power, Printers, Users,
Region, Date & Time, Color, Wacom, Thunderbolt, WWAN, Removable Media, About, Usage) work
**without mutter**. Stage-1 plan: lnome-settings shows the `[r]` pages itself and opens
`gnome-control-center <panel>` for the `[x]` ones (run with `XDG_CURRENT_DESKTOP=lnome:GNOME`,
otherwise it hides panels). The RAM costs nothing until it is opened. Each one can be replaced later.

### Recommendations for the `[ ]` items
- **Search** → `[d]` for now; the launcher searches apps by name. Search providers can be added later.
- **Location services** → `[x]` (geoclue, needed for auto timezone and night-light sunset).
- **Sharing** → `[x]` for device name + SSH toggle; RDP/media sharing `[d]` unless you use them.
- **Software updates** → `[d]` (show a "run your distro updater" link).
- **Window buttons / focus mode** → `[r]`, cheap: the compositor draws nothing, GTK reads the `button-layout` gsetting.
- **Logout inhibitor dialog** → `[r]`, small, and it keeps you from losing unsaved work.
- **Keyring unlock prompt** → `[x]`: `gcr-prompter` (standalone GTK) works without gnome-shell.
- **Input methods (IBus)** → `[x]` if you type CJK/emoji input; otherwise `[d]`.
- **XDG autostart** → `[x]`: systemd's `xdg-autostart-generator` does it for free.
- **Portal backend** → `[x]`: `xdg-desktop-portal-gnome` + `-gtk`. niri implements mutter's ScreenCast D-Bus API so the GNOME portal works for screen sharing.
- **FileManager1 / inode/directory / Trash** → FHI, when we get there (owner's decision).

---

## E. Shell widgets (each one toggleable, with its cost shown)

- [r] **Corner widget** — wifi, battery % + time left, audio, keyboard layout (click → layout popup), optional stats
- [r] **Center widget** — time + day/date
- [r] **Media widget** (optional) — MPRIS now playing, play/pause/next, album art
- [r] **Cost view** in settings: per widget CPU time, wakeups/sec, memory; "turning this off saves ~X"
