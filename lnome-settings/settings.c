// lnome-settings: the options table, loading/saving, and the niri config generator.
#include "settings.h"

#include <stdio.h>
#include <string.h>

// Rows leave the trailing fields they don't use (choices) out.
#pragma GCC diagnostic ignored "-Wmissing-field-initializers"
// clang-format off
const Option OPTIONS[] = {
	// group, key, type, default, min, max, step, label, subtitle, unit, section, depends
	{"windows", "focus-ring", OPT_BOOL, "true", 0, 0, 0, "Focus ring",
	 "Coloured outline around the focused window", NULL, "Focus ring", NULL},
	{"windows", "focus-ring-width", OPT_INT, "4", 1, 16, 1, "Width", NULL, "px", "Focus ring", "windows.focus-ring"},
	{"windows", "focus-ring-color", OPT_COLOR, "#7fc8ff", 0, 0, 0, "Colour", NULL, NULL, "Focus ring", "windows.focus-ring"},
	{"windows", "focus-ring-inactive-color", OPT_COLOR, "#505050", 0, 0, 0, "Colour on other monitors",
	 "The focused window of a monitor you're not using", NULL, "Focus ring", "windows.focus-ring"},

	{"windows", "border", OPT_BOOL, "false", 0, 0, 0, "Border",
	 "Outline around every window, not just the focused one", NULL, "Border", NULL},
	{"windows", "border-width", OPT_INT, "4", 1, 16, 1, "Width", NULL, "px", "Border", "windows.border"},
	{"windows", "border-active-color", OPT_COLOR, "#ffc87f", 0, 0, 0, "Focused window", NULL, NULL, "Border", "windows.border"},
	{"windows", "border-inactive-color", OPT_COLOR, "#505050", 0, 0, 0, "Other windows", NULL, NULL, "Border", "windows.border"},

	{"windows", "ring-behind-transparent", OPT_BOOL, "false", 0, 0, 0, "Fill behind transparent windows",
	 "Off: transparent windows (like FHI) show what's behind them. On: niri's default, the ring "
	 "colour fills in behind them", NULL, "Look", NULL},
	{"windows", "corner-radius", OPT_INT, "0", 0, 32, 1, "Rounded corners",
	 "Rounds the window, focus ring and border; 0 = as the app draws itself", "px", "Look", NULL},
	{"windows", "shadows", OPT_BOOL, "false", 0, 0, 0, "Shadows", "Drop shadows under windows", NULL, "Look", NULL},
	{"windows", "gaps", OPT_INT, "16", 0, 64, 1, "Gaps", "Space between windows and around the screen edge", "px", "Look", NULL},

	{"windows", "focus-follows-mouse", OPT_BOOL, "false", 0, 0, 0, "Focus follows the mouse",
	 "Focus a window by moving the pointer over it, without clicking", NULL, "Behaviour", NULL},

	{"animations", "enabled", OPT_BOOL, "true", 0, 0, 0, "Animations", NULL, NULL, "Animations", NULL},
	{"animations", "slowdown", OPT_DOUBLE, "1.0", 0.25, 3.0, 0.05, "Duration",
	 "1 = normal; lower is faster, higher is slower", "×", "Animations", "animations.enabled"},

	{"dock", "autohide", OPT_BOOL, "true", 0, 0, 0, "Hide automatically",
	 "Slides away until the pointer touches the screen edge", NULL, "Dock", NULL},
	{"dock", "hide-delay", OPT_INT, "350", 0, 3000, 50, "Hide after",
	 "How long the dock stays after the pointer leaves it", "ms", "Dock", "dock.autohide"},
	{"dock", "running-dots", OPT_BOOL, "true", 0, 0, 0, "Running indicators",
	 "Dots next to apps that have windows open", NULL, "Dock", NULL},

	{"topbar", "enabled", OPT_BOOL, "true", 0, 0, 0, "Show the top bar", "Clock and status pills", NULL, "Top bar", NULL},
	{"topbar", "reserve-space", OPT_BOOL, "true", 0, 0, 0, "Keep windows below it",
	 "Off: maximized windows go under the pills", NULL, "Top bar", "topbar.enabled"},
	{"topbar", "clock", OPT_BOOL, "true", 0, 0, 0, "Time", NULL, NULL, "Clock", "topbar.enabled"},
	{"topbar", "clock-24h", OPT_BOOL, "true", 0, 0, 0, "24-hour time", "Off: 8:05 PM", NULL, "Clock", "topbar.clock"},
	{"topbar", "clock-seconds", OPT_BOOL, "false", 0, 0, 0, "Seconds", NULL, NULL, "Clock", "topbar.clock"},
	{"topbar", "date", OPT_BOOL, "true", 0, 0, 0, "Date", NULL, NULL, "Clock", "topbar.enabled"},
	{"topbar", "date-format", OPT_CHOICE, "weekday-day-month", 0, 0, 0, "Date format", NULL, NULL, "Clock", "topbar.date",
	 "weekday-day-month=%a %e %b|day-month=%e %b|long=%A %e %B|weekday=%A|numeric=%d/%m|numeric-year=%d/%m/%Y|iso=%Y-%m-%d|us=%m/%d/%Y"},
	{"topbar", "layout", OPT_BOOL, "true", 0, 0, 0, "Keyboard layout", NULL, NULL, "Status pill", "topbar.enabled"},
	{"topbar", "volume", OPT_BOOL, "true", 0, 0, 0, "Volume", NULL, NULL, "Status pill", "topbar.enabled"},
	{"topbar", "volume-percent", OPT_BOOL, "true", 0, 0, 0, "Volume percentage", NULL, NULL, "Status pill", "topbar.volume"},
	{"topbar", "network", OPT_BOOL, "true", 0, 0, 0, "Network", NULL, NULL, "Status pill", "topbar.enabled"},
	{"topbar", "network-name", OPT_BOOL, "true", 0, 0, 0, "Wi-Fi network name", "Off: just the signal icon", NULL,
	 "Status pill", "topbar.network"},
	{"topbar", "battery", OPT_BOOL, "true", 0, 0, 0, "Battery", NULL, NULL, "Status pill", "topbar.enabled"},
	{"topbar", "battery-percent", OPT_BOOL, "true", 0, 0, 0, "Battery percentage", NULL, NULL, "Status pill", "topbar.battery"},
	{"topbar", "battery-time", OPT_BOOL, "true", 0, 0, 0, "Battery time left",
	 "Hours and minutes until empty (or until full while charging)", NULL, "Status pill", "topbar.battery"},
	{"topbar", "cpu", OPT_BOOL, "false", 0, 0, 0, "CPU usage", "All cores together, updated every 2 seconds", NULL,
	 "Status pill", "topbar.enabled"},
	{"topbar", "ram", OPT_BOOL, "false", 0, 0, 0, "Memory usage", "RAM in use", NULL, "Status pill", "topbar.enabled"},
	{"topbar", "disk", OPT_BOOL, "false", 0, 0, 0, "Disk usage", "Space used on the system disk (/)", NULL, "Status pill",
	 "topbar.enabled"},

	{"idle", "lock-after", OPT_INT, "5", 0, 240, 1, "Lock the screen after",
	 "Minutes without input; 0 = never", "min", "When idle", NULL},
	{"idle", "screen-off-after", OPT_INT, "10", 0, 240, 1, "Turn the screens off after",
	 "Minutes without input; 0 = never", "min", "When idle", NULL},
	{"idle", "lock-before-suspend", OPT_BOOL, "true", 0, 0, 0, "Lock before suspending",
	 "So the computer wakes up locked", NULL, "When idle", NULL},
};
// clang-format on
const size_t N_OPTIONS = G_N_ELEMENTS(OPTIONS);

const Page PAGES[] = {
	{"windows", "Windows", "preferences-desktop-appearance-symbolic"},
	{"animations", "Animations", "preferences-desktop-screensaver-symbolic"},
	{"dock", "Dock", "view-app-grid-symbolic"},
	{"topbar", "Top Bar", "preferences-system-time-symbolic"},
	{"idle", "Lock & Idle", "system-lock-screen-symbolic"},
};
const size_t N_PAGES = G_N_ELEMENTS(PAGES);

const Option *settings_find(const char *group, const char *key) {
	for (size_t i = 0; i < N_OPTIONS; i++)
		if (!strcmp(OPTIONS[i].group, group) && !strcmp(OPTIONS[i].key, key))
			return &OPTIONS[i];
	return NULL;
}

char *settings_dir(void) {
	return g_build_filename(g_get_user_config_dir(), "lnome", NULL);
}

static char *ini_path(void) {
	g_autofree char *dir = settings_dir();
	return g_build_filename(dir, "settings.ini", NULL);
}

GKeyFile *settings_load(void) {
	GKeyFile *kf = g_key_file_new();
	g_autofree char *path = ini_path();
	g_key_file_load_from_file(kf, path, G_KEY_FILE_KEEP_COMMENTS, NULL);
	// Fill in defaults and clamp out-of-range values, so every reader sees a complete file.
	for (size_t i = 0; i < N_OPTIONS; i++) {
		const Option *o = &OPTIONS[i];
		g_autofree char *v = g_key_file_get_value(kf, o->group, o->key, NULL);
		if (!v) {
			g_key_file_set_value(kf, o->group, o->key, o->def);
			continue;
		}
		if (o->type == OPT_INT || o->type == OPT_DOUBLE) {
			double d = g_ascii_strtod(v, NULL);
			if (d < o->min || d > o->max)
				g_key_file_set_value(kf, o->group, o->key, o->def);
		}
		if (o->type == OPT_CHOICE) {
			char **ids, **labels;
			settings_choices(o, &ids, &labels);
			if (!g_strv_contains((const char *const *)ids, v))
				g_key_file_set_value(kf, o->group, o->key, o->def);
			g_strfreev(ids);
			g_strfreev(labels);
		}
	}
	return kf;
}

void settings_choices(const Option *o, char ***ids, char ***labels) {
	g_auto(GStrv) items = g_strsplit(o->choices ? o->choices : "", "|", -1);
	guint n = g_strv_length(items);
	*ids = g_new0(char *, n + 1);
	*labels = g_new0(char *, n + 1);
	g_autoptr(GDateTime) now = g_date_time_new_now_local();
	for (guint i = 0; i < n; i++) {
		char *eq = strchr(items[i], '=');
		(*ids)[i] = eq ? g_strndup(items[i], eq - items[i]) : g_strdup(items[i]);
		const char *label = eq ? eq + 1 : items[i];
		char *shown = strchr(label, '%') ? g_date_time_format(now, label) : NULL;
		if (shown) { // %e pads single-digit days with a space: "Tue  8 Dec"
			char *w = shown;
			for (const char *r = shown; *r; r++)
				if (!(*r == ' ' && (w == shown || w[-1] == ' ')))
					*w++ = *r;
			*w = '\0';
		}
		(*labels)[i] = shown ? g_strstrip(shown) : g_strdup(label);
	}
}

gboolean settings_get_bool(GKeyFile *kf, const char *group, const char *key) {
	return g_key_file_get_boolean(kf, group, key, NULL);
}

int settings_get_int(GKeyFile *kf, const char *group, const char *key) {
	return g_key_file_get_integer(kf, group, key, NULL);
}

double settings_get_double(GKeyFile *kf, const char *group, const char *key) {
	return g_key_file_get_double(kf, group, key, NULL);
}

char *settings_get_string(GKeyFile *kf, const char *group, const char *key) {
	return g_key_file_get_string(kf, group, key, NULL);
}

static gboolean write_atomically(const char *path, const char *data, GError **err) {
	g_autofree char *dir = g_path_get_dirname(path);
	g_mkdir_with_parents(dir, 0755);
	return g_file_set_contents(path, data, -1, err); // writes a temp file and renames it
}

gboolean settings_save(GKeyFile *kf, GError **err) {
	g_autofree char *path = ini_path();
	g_key_file_set_comment(kf, NULL, NULL,
		" lnome settings, written by lnome-settings. Read by niri (through settings.kdl),\n"
		" lnome-shell and swayidle. Editing by hand works too.",
		NULL);
	g_autofree char *data = g_key_file_to_data(kf, NULL, NULL);
	return write_atomically(path, data, err) && settings_write_kdl(kf, err);
}

// A colour from the file, checked to be a "#hex" niri understands.
static char *color(GKeyFile *kf, const char *group, const char *key) {
	g_autofree char *c = settings_get_string(kf, group, key);
	size_t n = c ? strlen(c) : 0;
	gboolean ok = n && c[0] == '#' && (n == 4 || n == 5 || n == 7 || n == 9);
	for (size_t i = 1; ok && i < n; i++)
		ok = g_ascii_isxdigit(c[i]);
	return g_strdup(ok ? c : settings_find(group, key)->def);
}

char *settings_generate_kdl(GKeyFile *kf) {
	GString *s = g_string_new(
		"// Generated by lnome Settings from settings.ini; changes here are overwritten.\n"
		"// config.kdl includes this file at its end, so these values override it.\n\n");
	char num[G_ASCII_DTOSTR_BUF_SIZE];

	g_autofree char *ring = color(kf, "windows", "focus-ring-color");
	g_autofree char *ring_in = color(kf, "windows", "focus-ring-inactive-color");
	g_autofree char *bord = color(kf, "windows", "border-active-color");
	g_autofree char *bord_in = color(kf, "windows", "border-inactive-color");
	g_string_append_printf(s,
		"layout {\n"
		"    gaps %d\n"
		"    focus-ring {\n"
		"        %s\n"
		"        width %d\n"
		"        active-color \"%s\"\n"
		"        inactive-color \"%s\"\n"
		"    }\n"
		"    border {\n"
		"        %s\n"
		"        width %d\n"
		"        active-color \"%s\"\n"
		"        inactive-color \"%s\"\n"
		"    }\n"
		"    shadow {\n"
		"        %s\n"
		"    }\n"
		"}\n\n",
		settings_get_int(kf, "windows", "gaps"),
		settings_get_bool(kf, "windows", "focus-ring") ? "on" : "off",
		settings_get_int(kf, "windows", "focus-ring-width"), ring, ring_in,
		settings_get_bool(kf, "windows", "border") ? "on" : "off",
		settings_get_int(kf, "windows", "border-width"), bord, bord_in,
		settings_get_bool(kf, "windows", "shadows") ? "on" : "off");

	int radius = settings_get_int(kf, "windows", "corner-radius");
	gboolean behind = settings_get_bool(kf, "windows", "ring-behind-transparent");
	if (!behind || radius > 0) {
		g_string_append(s, "window-rule {\n");
		if (!behind)
			g_string_append(s, "    // Keep the focus ring and border from filling in behind transparent windows.\n"
							   "    draw-border-with-background false\n");
		if (radius > 0)
			g_string_append_printf(s, "    geometry-corner-radius %d\n    clip-to-geometry true\n", radius);
		g_string_append(s, "}\n\n");
	}

	g_ascii_formatd(num, sizeof num, "%.2f", settings_get_double(kf, "animations", "slowdown"));
	g_string_append_printf(s, "animations {\n    %s\n    slowdown %s\n}\n",
		settings_get_bool(kf, "animations", "enabled") ? "on" : "off", num);

	if (settings_get_bool(kf, "windows", "focus-follows-mouse"))
		g_string_append(s, "\ninput {\n    focus-follows-mouse max-scroll-amount=\"0%\"\n}\n");
	return g_string_free(s, FALSE);
}

gboolean settings_write_kdl(GKeyFile *kf, GError **err) {
	g_autofree char *dir = settings_dir();
	g_autofree char *path = g_build_filename(dir, "settings.kdl", NULL);
	g_autofree char *kdl = settings_generate_kdl(kf);
	// Unchanged: don't touch the file (niri would reload for nothing).
	g_autofree char *old = NULL;
	if (g_file_get_contents(path, &old, NULL, NULL) && !strcmp(old, kdl))
		return TRUE;
	return write_atomically(path, kdl, err);
}

char **settings_idle_argv(GKeyFile *kf) {
	GPtrArray *a = g_ptr_array_new();
	g_ptr_array_add(a, g_strdup("swayidle"));
	g_ptr_array_add(a, g_strdup("-w"));
	int lock = settings_get_int(kf, "idle", "lock-after");
	int off = settings_get_int(kf, "idle", "screen-off-after");
	if (lock > 0) {
		g_ptr_array_add(a, g_strdup("timeout"));
		g_ptr_array_add(a, g_strdup_printf("%d", lock * 60));
		g_ptr_array_add(a, g_strdup("lnome-lock"));
	}
	if (off > 0) {
		g_ptr_array_add(a, g_strdup("timeout"));
		g_ptr_array_add(a, g_strdup_printf("%d", off * 60));
		g_ptr_array_add(a, g_strdup("niri msg action power-off-monitors"));
		// Screens come back on by themselves at the next input.
	}
	if (settings_get_bool(kf, "idle", "lock-before-suspend")) {
		g_ptr_array_add(a, g_strdup("before-sleep"));
		g_ptr_array_add(a, g_strdup("lnome-lock"));
	}
	g_ptr_array_add(a, NULL);
	return (char **)g_ptr_array_free(a, FALSE);
}
