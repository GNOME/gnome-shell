// lnome Settings: lnome's own settings app (C + GTK4).
//
//   lnome-settings              the window
//   lnome-settings --apply      write settings.ini (defaults filled in) and settings.kdl, then exit
//   lnome-settings --run-idle   exec swayidle with the [idle] settings (spawned at login)
//
// Pages built from the options table (settings.c) plus Appearance (GNOME's own keys: dark
// style, wallpaper, text size) and GNOME Settings (links to its panels for what lnome keeps
// from GNOME: Wi-Fi, sound, users, …). Every change is saved and applied immediately.
#include <gtk/gtk.h>
#include <errno.h>
#include <signal.h>
#include <string.h>
#include <unistd.h>

#include "settings.h"

#define APP_ID "dev.lnome.Settings"

typedef struct {
	GKeyFile *kf;
	guint save_id;
	gboolean idle_dirty;
	GPtrArray *dependents; // RowDep*
	GtkWidget *banner;
	GtkWidget *banner_label;
	GtkWidget *banner_button;
	GtkWindow *window;
} App;

typedef struct {
	GtkWidget *row;
	const Option *on; // the bool this row depends on
} RowDep;

static App app;

// ---- applying -------------------------------------------------------------------------------

static char *niri_binary(void) {
	char *p = g_find_program_in_path("niri");
	return p ? p : g_build_filename(g_get_home_dir(), ".local/lnome/bin/niri", NULL);
}

static char *config_path(void) {
	g_autofree char *dir = settings_dir();
	return g_build_filename(dir, "config.kdl", NULL);
}

static gboolean config_includes_settings(void) {
	g_autofree char *path = config_path();
	g_autofree char *text = NULL;
	if (!g_file_get_contents(path, &text, NULL, NULL))
		return TRUE; // no config yet: niri writes the default one, which includes it
	return strstr(text, "\"settings.kdl\"") != NULL;
}

static void show_banner(const char *text, gboolean offer_fix) {
	gtk_label_set_text(GTK_LABEL(app.banner_label), text);
	gtk_widget_set_visible(app.banner_button, offer_fix);
	gtk_revealer_set_reveal_child(GTK_REVEALER(app.banner), text != NULL);
}

static void check_include(void) {
	if (!config_includes_settings())
		show_banner("Your config.kdl doesn't include settings.kdl, so window settings have no effect.", TRUE);
}

static void on_add_include(GtkButton *b, gpointer _) {
	(void)b;
	g_autofree char *path = config_path();
	g_autofree char *text = NULL;
	if (!g_file_get_contents(path, &text, NULL, NULL))
		return;
	g_autofree char *new_text = g_strconcat(text, g_str_has_suffix(text, "\n") ? "" : "\n",
		"\n// lnome Settings (lnome-settings) writes this file; keep this line last so it wins.\n"
		"include optional=true \"settings.kdl\"\n",
		NULL);
	GError *err = NULL;
	if (!g_file_set_contents(path, new_text, -1, &err)) {
		show_banner(err->message, FALSE);
		g_error_free(err);
		return;
	}
	show_banner(NULL, FALSE);
}

static void on_validated(GObject *src, GAsyncResult *res, gpointer _) {
	GSubprocess *p = G_SUBPROCESS(src);
	g_autofree char *out = NULL;
	if (!g_subprocess_communicate_utf8_finish(p, res, &out, NULL, NULL))
		return;
	if (g_subprocess_get_if_exited(p) && g_subprocess_get_exit_status(p) != 0) {
		g_autofree char *msg = g_strdup_printf("niri rejected the generated settings (it keeps the old ones):\n%s",
			out ? g_strstrip(out) : "");
		show_banner(msg, FALSE);
	} else if (config_includes_settings()) {
		show_banner(NULL, FALSE);
	}
}

/// Runs `niri validate` on the config (which includes settings.kdl) in the background.
static void validate(void) {
	g_autofree char *niri = niri_binary();
	g_autofree char *cfg = config_path();
	if (!g_file_test(cfg, G_FILE_TEST_EXISTS))
		return;
	GSubprocess *p = g_subprocess_new(G_SUBPROCESS_FLAGS_STDOUT_PIPE | G_SUBPROCESS_FLAGS_STDERR_MERGE, NULL,
		niri, "validate", "-c", cfg, NULL);
	if (p) {
		g_subprocess_communicate_utf8_async(p, NULL, NULL, on_validated, NULL);
		g_object_unref(p);
	}
}

static void spawn_detached(const char *const *argv) {
	GError *err = NULL;
	GSubprocessLauncher *l = g_subprocess_launcher_new(G_SUBPROCESS_FLAGS_STDOUT_SILENCE | G_SUBPROCESS_FLAGS_STDERR_SILENCE);
	GSubprocess *p = g_subprocess_launcher_spawnv(l, argv, &err);
	if (!p) {
		g_warning("cannot start %s: %s", argv[0], err->message);
		g_error_free(err);
	}
	g_clear_object(&p);
	g_object_unref(l);
}

/// swayidle reads its timeouts only at start: replace the running one.
static void restart_idle(void) {
	const char *pk[] = {"pkill", "-x", "swayidle", NULL};
	g_spawn_sync(NULL, (char **)pk, NULL, G_SPAWN_SEARCH_PATH | G_SPAWN_STDOUT_TO_DEV_NULL | G_SPAWN_STDERR_TO_DEV_NULL,
		NULL, NULL, NULL, NULL, NULL, NULL);
	const char *argv[] = {"setsid", "-f", "lnome-settings", "--run-idle", NULL};
	spawn_detached(argv);
}

static gboolean do_save(gpointer _) {
	app.save_id = 0;
	GError *err = NULL;
	if (!settings_save(app.kf, &err)) {
		show_banner(err->message, FALSE);
		g_error_free(err);
		return G_SOURCE_REMOVE;
	}
	validate();
	if (app.idle_dirty) {
		app.idle_dirty = FALSE;
		restart_idle();
	}
	return G_SOURCE_REMOVE;
}

static void changed(const Option *o) {
	if (!strcmp(o->group, "idle"))
		app.idle_dirty = TRUE;
	if (app.save_id)
		g_source_remove(app.save_id);
	app.save_id = g_timeout_add(250, do_save, NULL);
}

static void update_dependents(void) {
	for (guint i = 0; i < app.dependents->len; i++) {
		RowDep *d = g_ptr_array_index(app.dependents, i);
		gboolean on = settings_get_bool(app.kf, d->on->group, d->on->key);
		// A chain (clock-seconds → clock → enabled) needs every link on.
		if (on && d->on->depends) {
			g_auto(GStrv) parts = g_strsplit(d->on->depends, ".", 2);
			on = settings_get_bool(app.kf, parts[0], parts[1]);
		}
		gtk_widget_set_sensitive(d->row, on);
	}
}

// ---- rows -----------------------------------------------------------------------------------

static void on_switch(GObject *sw, GParamSpec *ps, gpointer data) {
	(void)ps;
	const Option *o = data;
	g_key_file_set_boolean(app.kf, o->group, o->key, gtk_switch_get_active(GTK_SWITCH(sw)));
	update_dependents();
	changed(o);
}

static void on_spin(GtkSpinButton *spin, gpointer data) {
	const Option *o = data;
	if (o->type == OPT_INT)
		g_key_file_set_integer(app.kf, o->group, o->key, gtk_spin_button_get_value_as_int(spin));
	else {
		char buf[G_ASCII_DTOSTR_BUF_SIZE];
		g_key_file_set_value(app.kf, o->group, o->key, g_ascii_formatd(buf, sizeof buf, "%.2f", gtk_spin_button_get_value(spin)));
	}
	changed(o);
}

static void on_color(GObject *btn, GParamSpec *ps, gpointer data) {
	(void)ps;
	const Option *o = data;
	GdkRGBA c;
	gtk_color_chooser_get_rgba(GTK_COLOR_CHOOSER(btn), &c);
	int r = (int)(c.red * 255 + .5), g = (int)(c.green * 255 + .5), b = (int)(c.blue * 255 + .5), a = (int)(c.alpha * 255 + .5);
	g_autofree char *hex = a >= 255 ? g_strdup_printf("#%02x%02x%02x", r, g, b) : g_strdup_printf("#%02x%02x%02x%02x", r, g, b, a);
	g_key_file_set_string(app.kf, o->group, o->key, hex);
	changed(o);
}

static void on_choice(GObject *dd, GParamSpec *ps, gpointer data) {
	(void)ps;
	const Option *o = data;
	char **ids, **labels;
	settings_choices(o, &ids, &labels);
	guint i = gtk_drop_down_get_selected(GTK_DROP_DOWN(dd));
	if (i < g_strv_length(ids)) {
		g_key_file_set_string(app.kf, o->group, o->key, ids[i]);
		changed(o);
	}
	g_strfreev(ids);
	g_strfreev(labels);
}

static GdkRGBA parse_hex(const char *hex) {
	GdkRGBA c = {0, 0, 0, 1};
	size_t n = strlen(hex);
	if (n == 9) { // gdk_rgba_parse doesn't take #rrggbbaa in GTK 4.8
		g_autofree char *rgb = g_strndup(hex, 7);
		gdk_rgba_parse(&c, rgb);
		c.alpha = g_ascii_strtoull(hex + 7, NULL, 16) / 255.0;
	} else {
		gdk_rgba_parse(&c, hex);
	}
	return c;
}

/// A row: title (+ subtitle) on the left, `control` on the right.
static GtkWidget *make_row(const char *title, const char *subtitle, GtkWidget *control) {
	GtkWidget *row = gtk_list_box_row_new();
	gtk_list_box_row_set_activatable(GTK_LIST_BOX_ROW(row), FALSE);
	GtkWidget *h = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 12);
	GtkWidget *v = gtk_box_new(GTK_ORIENTATION_VERTICAL, 2);
	gtk_widget_set_hexpand(v, TRUE);
	gtk_widget_set_valign(v, GTK_ALIGN_CENTER);
	GtkWidget *t = gtk_label_new(title);
	gtk_label_set_xalign(GTK_LABEL(t), 0);
	gtk_label_set_wrap(GTK_LABEL(t), TRUE);
	gtk_box_append(GTK_BOX(v), t);
	if (subtitle) {
		GtkWidget *s = gtk_label_new(subtitle);
		gtk_label_set_xalign(GTK_LABEL(s), 0);
		gtk_label_set_wrap(GTK_LABEL(s), TRUE);
		gtk_widget_add_css_class(s, "subtitle");
		gtk_box_append(GTK_BOX(v), s);
	}
	gtk_box_append(GTK_BOX(h), v);
	if (control) {
		gtk_widget_set_valign(control, GTK_ALIGN_CENTER);
		gtk_box_append(GTK_BOX(h), control);
	}
	gtk_list_box_row_set_child(GTK_LIST_BOX_ROW(row), h);
	return row;
}

static GtkWidget *option_row(const Option *o) {
	GtkWidget *control = NULL;
	switch (o->type) {
	case OPT_BOOL:
		control = gtk_switch_new();
		gtk_switch_set_active(GTK_SWITCH(control), settings_get_bool(app.kf, o->group, o->key));
		g_signal_connect(control, "notify::active", G_CALLBACK(on_switch), (gpointer)o);
		break;
	case OPT_INT:
	case OPT_DOUBLE: {
		GtkWidget *spin = gtk_spin_button_new_with_range(o->min, o->max, o->step);
		gtk_spin_button_set_digits(GTK_SPIN_BUTTON(spin), o->type == OPT_INT ? 0 : 2);
		gtk_spin_button_set_value(GTK_SPIN_BUTTON(spin), o->type == OPT_INT ? settings_get_int(app.kf, o->group, o->key)
																			 : settings_get_double(app.kf, o->group, o->key));
		g_signal_connect(spin, "value-changed", G_CALLBACK(on_spin), (gpointer)o);
		control = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6);
		gtk_box_append(GTK_BOX(control), spin);
		if (o->unit) {
			GtkWidget *u = gtk_label_new(o->unit);
			gtk_widget_add_css_class(u, "dim-label");
			gtk_box_append(GTK_BOX(control), u);
		}
		break;
	}
	case OPT_CHOICE: {
		char **ids, **labels;
		settings_choices(o, &ids, &labels);
		control = gtk_drop_down_new_from_strings((const char *const *)labels);
		g_autofree char *cur = settings_get_string(app.kf, o->group, o->key);
		for (guint i = 0; ids[i]; i++)
			if (!g_strcmp0(ids[i], cur))
				gtk_drop_down_set_selected(GTK_DROP_DOWN(control), i);
		g_signal_connect(control, "notify::selected", G_CALLBACK(on_choice), (gpointer)o);
		g_strfreev(ids);
		g_strfreev(labels);
		break;
	}
	case OPT_COLOR: {
		g_autofree char *hex = settings_get_string(app.kf, o->group, o->key);
		GdkRGBA c = parse_hex(hex ? hex : o->def);
		control = gtk_color_button_new_with_rgba(&c);
		gtk_color_chooser_set_use_alpha(GTK_COLOR_CHOOSER(control), TRUE);
		g_signal_connect(control, "notify::rgba", G_CALLBACK(on_color), (gpointer)o);
		break;
	}
	}
	GtkWidget *row = make_row(o->label, o->subtitle, control);
	if (o->depends) {
		g_auto(GStrv) parts = g_strsplit(o->depends, ".", 2);
		RowDep *d = g_new0(RowDep, 1);
		d->row = row;
		d->on = settings_find(parts[0], parts[1]);
		if (d->on)
			g_ptr_array_add(app.dependents, d);
		else
			g_free(d);
	}
	return row;
}

static GtkWidget *new_list(void) {
	GtkWidget *list = gtk_list_box_new();
	gtk_list_box_set_selection_mode(GTK_LIST_BOX(list), GTK_SELECTION_NONE);
	gtk_widget_add_css_class(list, "lnome-list");
	return list;
}

static void add_heading(GtkWidget *page, const char *text) {
	GtkWidget *h = gtk_label_new(text);
	gtk_label_set_xalign(GTK_LABEL(h), 0);
	gtk_widget_add_css_class(h, "lnome-heading");
	gtk_box_append(GTK_BOX(page), h);
}

/// A scrollable page column, centred like GNOME Settings'.
static GtkWidget *new_page(GtkWidget **column) {
	GtkWidget *scroll = gtk_scrolled_window_new();
	gtk_scrolled_window_set_policy(GTK_SCROLLED_WINDOW(scroll), GTK_POLICY_NEVER, GTK_POLICY_AUTOMATIC);
	*column = gtk_box_new(GTK_ORIENTATION_VERTICAL, 0);
	gtk_widget_add_css_class(*column, "lnome-page");
	gtk_widget_set_halign(*column, GTK_ALIGN_CENTER);
	gtk_widget_set_size_request(*column, 560, -1);
	gtk_scrolled_window_set_child(GTK_SCROLLED_WINDOW(scroll), *column);
	return scroll;
}

static GtkWidget *options_page(const char *group) {
	GtkWidget *column;
	GtkWidget *scroll = new_page(&column);
	const char *section = NULL;
	GtkWidget *list = NULL;
	for (size_t i = 0; i < N_OPTIONS; i++) {
		const Option *o = &OPTIONS[i];
		if (strcmp(o->group, group))
			continue;
		if (!section || strcmp(section, o->section)) {
			section = o->section;
			add_heading(column, section);
			list = new_list();
			gtk_box_append(GTK_BOX(column), list);
		}
		gtk_list_box_append(GTK_LIST_BOX(list), option_row(o));
	}
	return scroll;
}

// ---- Appearance (GNOME's keys) -------------------------------------------------------------

static void apply_dark(GSettings *gs) {
	g_autofree char *scheme = g_settings_get_string(gs, "color-scheme");
	g_object_set(gtk_settings_get_default(), "gtk-application-prefer-dark-theme", !g_strcmp0(scheme, "prefer-dark"), NULL);
}

static void on_dark(GObject *sw, GParamSpec *ps, gpointer data) {
	(void)ps;
	GSettings *gs = data;
	g_settings_set_string(gs, "color-scheme", gtk_switch_get_active(GTK_SWITCH(sw)) ? "prefer-dark" : "default");
	apply_dark(gs);
}

static void restart_wallpaper(void) {
	const char *pk[] = {"pkill", "-x", "swaybg", NULL};
	g_spawn_sync(NULL, (char **)pk, NULL, G_SPAWN_SEARCH_PATH | G_SPAWN_STDOUT_TO_DEV_NULL | G_SPAWN_STDERR_TO_DEV_NULL,
		NULL, NULL, NULL, NULL, NULL, NULL);
	const char *argv[] = {"setsid", "-f", "lnome-wallpaper", NULL};
	spawn_detached(argv);
}

static void on_wallpaper_chosen(GtkNativeDialog *d, int response, gpointer _) {
	if (response == GTK_RESPONSE_ACCEPT) {
		g_autoptr(GFile) f = gtk_file_chooser_get_file(GTK_FILE_CHOOSER(d));
		g_autofree char *uri = g_file_get_uri(f);
		g_autoptr(GSettings) bg = g_settings_new("org.gnome.desktop.background");
		g_settings_set_string(bg, "picture-uri", uri);
		g_settings_set_string(bg, "picture-uri-dark", uri);
		g_settings_sync();
		restart_wallpaper();
	}
	g_object_unref(d);
}

static void on_choose_wallpaper(GtkButton *b, gpointer _) {
	(void)b;
	GtkFileChooserNative *d = gtk_file_chooser_native_new("Choose a Wallpaper", app.window, GTK_FILE_CHOOSER_ACTION_OPEN, "_Choose", "_Cancel");
	GtkFileFilter *f = gtk_file_filter_new();
	gtk_file_filter_set_name(f, "Images");
	gtk_file_filter_add_mime_type(f, "image/*");
	gtk_file_chooser_add_filter(GTK_FILE_CHOOSER(d), f);
	g_object_unref(f);
	g_signal_connect(d, "response", G_CALLBACK(on_wallpaper_chosen), NULL);
	gtk_native_dialog_show(GTK_NATIVE_DIALOG(d));
}

static void on_text_scale(GtkSpinButton *spin, gpointer data) {
	g_settings_set_double(data, "text-scaling-factor", gtk_spin_button_get_value(spin));
}

static GtkWidget *appearance_page(void) {
	GtkWidget *column;
	GtkWidget *scroll = new_page(&column);
	GSettings *iface = g_settings_new("org.gnome.desktop.interface"); // lives as long as the app

	add_heading(column, "Style");
	GtkWidget *list = new_list();
	gtk_box_append(GTK_BOX(column), list);
	GtkWidget *dark = gtk_switch_new();
	g_autofree char *scheme = g_settings_get_string(iface, "color-scheme");
	gtk_switch_set_active(GTK_SWITCH(dark), !g_strcmp0(scheme, "prefer-dark"));
	g_signal_connect(dark, "notify::active", G_CALLBACK(on_dark), iface);
	gtk_list_box_append(GTK_LIST_BOX(list), make_row("Dark style", "Apps that follow GNOME's style switch to dark", dark));

	GtkWidget *scale = gtk_spin_button_new_with_range(0.5, 3.0, 0.05);
	gtk_spin_button_set_digits(GTK_SPIN_BUTTON(scale), 2);
	gtk_spin_button_set_value(GTK_SPIN_BUTTON(scale), g_settings_get_double(iface, "text-scaling-factor"));
	g_signal_connect(scale, "value-changed", G_CALLBACK(on_text_scale), iface);
	gtk_list_box_append(GTK_LIST_BOX(list), make_row("Text size", "Scales the text in apps; 1 = normal", scale));

	add_heading(column, "Wallpaper");
	list = new_list();
	gtk_box_append(GTK_BOX(column), list);
	GtkWidget *choose = gtk_button_new_with_label("Choose…");
	g_signal_connect(choose, "clicked", G_CALLBACK(on_choose_wallpaper), NULL);
	gtk_list_box_append(GTK_LIST_BOX(list), make_row("Wallpaper", "Shared with GNOME", choose));
	apply_dark(iface);
	return scroll;
}

// ---- GNOME Settings links -------------------------------------------------------------------

static void on_open_panel(GtkButton *b, gpointer panel) {
	(void)b;
	const char *argv[] = {"gnome-control-center", panel, NULL};
	spawn_detached(argv);
}

static GtkWidget *gnome_page(void) {
	static const char *const panels[][3] = {
		{"Connections", "wifi", "Wi-Fi"},
		{"Connections", "network", "Network and VPN"},
		{"Connections", "bluetooth", "Bluetooth"},
		{"Devices", "display", "Displays"},
		{"Devices", "sound", "Sound"},
		{"Devices", "power", "Power"},
		{"Devices", "keyboard", "Keyboard and shortcuts"},
		{"Devices", "mouse", "Mouse and touchpad"},
		{"Devices", "printers", "Printers"},
		{"Devices", "removable-media", "Removable media"},
		{"Devices", "color", "Colour profiles"},
		{"System", "user-accounts", "Users"},
		{"System", "region", "Region and language"},
		{"System", "datetime", "Date and time"},
		{"System", "universal-access", "Accessibility"},
		{"System", "default-apps", "Default apps"},
		{"System", "applications", "Apps and permissions"},
		{"System", "privacy", "Privacy"},
		{"System", "sharing", "Sharing"},
		{"System", "online-accounts", "Online accounts"},
		{"System", "info-overview", "About this computer"},
	};
	GtkWidget *column;
	GtkWidget *scroll = new_page(&column);
	GtkWidget *note = gtk_label_new("These parts of GNOME work in lnome as they are, so they open in GNOME Settings.");
	gtk_label_set_wrap(GTK_LABEL(note), TRUE);
	gtk_label_set_xalign(GTK_LABEL(note), 0);
	gtk_widget_add_css_class(note, "dim-label");
	gtk_box_append(GTK_BOX(column), note);
	const char *section = NULL;
	GtkWidget *list = NULL;
	for (size_t i = 0; i < G_N_ELEMENTS(panels); i++) {
		if (!section || strcmp(section, panels[i][0])) {
			section = panels[i][0];
			add_heading(column, section);
			list = new_list();
			gtk_box_append(GTK_BOX(column), list);
		}
		GtkWidget *open = gtk_button_new_from_icon_name("adw-external-link-symbolic");
		gtk_widget_set_tooltip_text(open, "Open in GNOME Settings");
		g_signal_connect(open, "clicked", G_CALLBACK(on_open_panel), (gpointer)panels[i][1]);
		gtk_list_box_append(GTK_LIST_BOX(list), make_row(panels[i][2], NULL, open));
	}
	return scroll;
}

// ---- window ---------------------------------------------------------------------------------

static const char CSS[] =
	".lnome-page { padding: 12px 24px 32px 24px; }"
	".lnome-heading { font-weight: bold; margin: 18px 4px 8px 4px; }"
	".lnome-list { border-radius: 12px; border: 1px solid alpha(currentColor, 0.12);"
	"  background-color: alpha(currentColor, 0.04); }"
	".lnome-list > row { padding: 10px 14px; min-height: 34px;"
	"  border-bottom: 1px solid alpha(currentColor, 0.08); }"
	".lnome-list > row:last-child { border-bottom: none; }"
	".lnome-list > row:first-child { border-top-left-radius: 12px; border-top-right-radius: 12px; }"
	".lnome-list > row:last-child { border-bottom-left-radius: 12px; border-bottom-right-radius: 12px; }"
	".subtitle { font-size: smaller; opacity: 0.65; }"
	".lnome-banner { padding: 8px 16px; background-color: alpha(#e5a50a, 0.25); }"
	"stacksidebar row { padding: 8px 10px; }";

static void add_page(GtkStack *stack, GtkWidget *page, const char *name, const char *title) {
	gtk_stack_add_titled(stack, page, name, title);
}

// --service: started at login, keeps the (hidden, already realized) window, so opening lnome
// Settings later is only a D-Bus activate + map instead of a cold GTK start.
static gboolean service_mode;
static gint64 t0;

// LNOME_SETTINGS_TRACE=1: startup timings on stderr.
static void trace(const char *what) {
	if (g_getenv("LNOME_SETTINGS_TRACE"))
		g_printerr("lnome-settings: %6.1f ms (wall %lld ms) %s\n", (g_get_monotonic_time() - t0) / 1000.0,
			(long long)(g_get_real_time() / 1000), what);
}

static void on_painted(GdkFrameClock *clock, gpointer _) {
	trace("frame painted");
	g_signal_handlers_disconnect_by_func(clock, on_painted, NULL);
}

static void on_map(GtkWidget *w, gpointer _) {
	trace("window mapped");
	GdkFrameClock *clock = gtk_widget_get_frame_clock(w);
	if (clock && g_getenv("LNOME_SETTINGS_TRACE"))
		g_signal_connect(clock, "after-paint", G_CALLBACK(on_painted), NULL);
}

static void build_window(GtkApplication *gapp) {
	trace("building window");
	GtkCssProvider *css = gtk_css_provider_new();
	gtk_css_provider_load_from_data(css, CSS, -1);
	gtk_style_context_add_provider_for_display(gdk_display_get_default(), GTK_STYLE_PROVIDER(css),
		GTK_STYLE_PROVIDER_PRIORITY_APPLICATION);
	g_object_unref(css);

	GtkWidget *win = gtk_application_window_new(gapp);
	app.window = GTK_WINDOW(win);
	gtk_window_set_title(GTK_WINDOW(win), "lnome Settings");
	gtk_window_set_default_size(GTK_WINDOW(win), 940, 680);
	gtk_window_set_icon_name(GTK_WINDOW(win), "preferences-system");

	GtkWidget *stack = gtk_stack_new();
	gtk_stack_set_transition_type(GTK_STACK(stack), GTK_STACK_TRANSITION_TYPE_CROSSFADE);
	gtk_stack_set_transition_duration(GTK_STACK(stack), 120);
	gtk_widget_set_hexpand(stack, TRUE);

	add_page(GTK_STACK(stack), appearance_page(), "appearance", "Appearance");
	for (size_t i = 0; i < N_PAGES; i++)
		add_page(GTK_STACK(stack), options_page(PAGES[i].group), PAGES[i].group, PAGES[i].title);
	add_page(GTK_STACK(stack), gnome_page(), "gnome", "GNOME Settings");
	update_dependents();

	GtkWidget *sidebar = gtk_stack_sidebar_new();
	gtk_stack_sidebar_set_stack(GTK_STACK_SIDEBAR(sidebar), GTK_STACK(stack));
	gtk_widget_set_size_request(sidebar, 210, -1);

	// Banner for problems (generated settings rejected, include missing).
	app.banner = gtk_revealer_new();
	GtkWidget *bbox = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 12);
	gtk_widget_add_css_class(bbox, "lnome-banner");
	app.banner_label = gtk_label_new(NULL);
	gtk_label_set_wrap(GTK_LABEL(app.banner_label), TRUE);
	gtk_label_set_xalign(GTK_LABEL(app.banner_label), 0);
	gtk_widget_set_hexpand(app.banner_label, TRUE);
	app.banner_button = gtk_button_new_with_label("Add it");
	g_signal_connect(app.banner_button, "clicked", G_CALLBACK(on_add_include), NULL);
	gtk_box_append(GTK_BOX(bbox), app.banner_label);
	gtk_box_append(GTK_BOX(bbox), app.banner_button);
	gtk_revealer_set_child(GTK_REVEALER(app.banner), bbox);

	GtkWidget *right = gtk_box_new(GTK_ORIENTATION_VERTICAL, 0);
	gtk_box_append(GTK_BOX(right), app.banner);
	gtk_widget_set_vexpand(stack, TRUE);
	gtk_box_append(GTK_BOX(right), stack);

	GtkWidget *body = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 0);
	gtk_box_append(GTK_BOX(body), sidebar);
	gtk_box_append(GTK_BOX(body), gtk_separator_new(GTK_ORIENTATION_VERTICAL));
	gtk_box_append(GTK_BOX(body), right);
	gtk_window_set_child(GTK_WINDOW(win), body);

	const char *page = g_getenv("LNOME_SETTINGS_PAGE"); // tests / deep links
	if (page && gtk_stack_get_child_by_name(GTK_STACK(stack), page))
		gtk_stack_set_visible_child_name(GTK_STACK(stack), page);

	check_include();
	g_signal_connect(win, "map", G_CALLBACK(on_map), NULL);
	trace("window built");
	if (service_mode) {
		gtk_window_set_hide_on_close(GTK_WINDOW(win), TRUE);
		gtk_widget_realize(win);
	}
}

static void activate(GtkApplication *gapp, gpointer _) {
	trace("activate");
	if (!app.window)
		build_window(gapp);
	gtk_window_present(app.window);
}

static void startup(GtkApplication *gapp, gpointer _) {
	trace("startup");
	if (service_mode) {
		g_application_hold(G_APPLICATION(gapp));
		build_window(gapp);
	}
}

int main(int argc, char **argv) {
	if (argc > 1 && !strcmp(argv[1], "--apply")) {
		g_autoptr(GKeyFile) kf = settings_load();
		GError *err = NULL;
		if (!settings_save(kf, &err)) {
			g_printerr("lnome-settings: %s\n", err->message);
			return 1;
		}
		return 0;
	}
	if (argc > 1 && !strcmp(argv[1], "--print-kdl")) {
		g_autoptr(GKeyFile) kf = settings_load();
		g_autofree char *kdl = settings_generate_kdl(kf);
		fputs(kdl, stdout);
		return 0;
	}
	if (argc > 1 && !strcmp(argv[1], "--run-idle")) {
		g_autoptr(GKeyFile) kf = settings_load();
		char **args = settings_idle_argv(kf);
		execvp(args[0], args);
		g_printerr("lnome-settings: cannot run swayidle: %s\n", g_strerror(errno));
		return 1;
	}

	t0 = g_get_monotonic_time();
	// GTK's GL renderer on NVIDIA costs ~300 ms more at startup, and a hidden window (--service)
	// can block the main loop for seconds in eglSwapBuffers. Software rendering is plenty here.
	g_setenv("GSK_RENDERER", "cairo", FALSE);
	GApplicationFlags flags = G_APPLICATION_DEFAULT_FLAGS;
	if (argc > 1 && !strcmp(argv[1], "--service")) {
		service_mode = TRUE;
		flags |= G_APPLICATION_IS_SERVICE;
		argc = 1; // nothing else for GApplication to parse
	}
	if (g_getenv("LNOME_SETTINGS_NON_UNIQUE")) // tests: don't hand over to a running instance
		flags |= G_APPLICATION_NON_UNIQUE;

	app.kf = settings_load();
	app.dependents = g_ptr_array_new_with_free_func(g_free);
	const char *id = g_getenv("LNOME_SETTINGS_APP_ID"); // tests: run beside the real one
	GtkApplication *gapp = gtk_application_new(id ? id : APP_ID, flags);
	g_signal_connect(gapp, "startup", G_CALLBACK(startup), NULL);
	g_signal_connect(gapp, "activate", G_CALLBACK(activate), NULL);
	int status = g_application_run(G_APPLICATION(gapp), argc, argv);
	if (app.save_id) { // flush a pending change
		g_source_remove(app.save_id);
		do_save(NULL);
	}
	g_object_unref(gapp);
	return status;
}
