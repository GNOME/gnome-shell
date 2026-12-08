// org.gnome.SessionManager for lnome (no gnome-session runs in an lnome session). Apps register
// "busy / unsaved work" inhibitors here — GTK's gtk_application_inhibit(), the desktop portals'
// Inhibit, anything written for GNOME — and Logout / Reboot / Shutdown (also gnome-session-quit,
// and the quick settings Power menu through `lnome-dialogs --end-session …`) open the End Session
// dialog: a 60 s countdown, or, while apps are blocking, the list of them and "… Anyway".
#include "dialogs.h"

#include <gio/gdesktopappinfo.h>
#include <string.h>

#define SM_NAME "org.gnome.SessionManager"
#define SM_PATH "/org/gnome/SessionManager"
#define COUNTDOWN 60

enum { INHIBIT_LOGOUT = 1, INHIBIT_SWITCH_USER = 2, INHIBIT_SUSPEND = 4, INHIBIT_IDLE = 8 };

static const char SM_XML[] =
	"<node><interface name='org.gnome.SessionManager'>"
	"<method name='RegisterClient'><arg type='s' name='app_id' direction='in'/>"
	"<arg type='s' name='client_startup_id' direction='in'/><arg type='o' name='client_id' direction='out'/></method>"
	"<method name='UnregisterClient'><arg type='o' name='client_id' direction='in'/></method>"
	"<method name='Inhibit'><arg type='s' name='app_id' direction='in'/><arg type='u' name='toplevel_xid' direction='in'/>"
	"<arg type='s' name='reason' direction='in'/><arg type='u' name='flags' direction='in'/>"
	"<arg type='u' name='inhibit_cookie' direction='out'/></method>"
	"<method name='Uninhibit'><arg type='u' name='inhibit_cookie' direction='in'/></method>"
	"<method name='IsInhibited'><arg type='u' name='flags' direction='in'/><arg type='b' name='is_inhibited' direction='out'/></method>"
	"<method name='GetInhibitors'><arg type='ao' name='inhibitors' direction='out'/></method>"
	"<method name='Logout'><arg type='u' name='mode' direction='in'/></method>"
	"<method name='Shutdown'/><method name='Reboot'/>"
	"<method name='CanShutdown'><arg type='b' name='is_available' direction='out'/></method>"
	"<method name='IsSessionRunning'><arg type='b' name='running' direction='out'/></method>"
	"<property name='SessionName' type='s' access='read'/>"
	"<property name='SessionIsActive' type='b' access='read'/>"
	"<property name='InhibitedActions' type='u' access='read'/>"
	"<signal name='InhibitorAdded'><arg type='o' name='id'/></signal>"
	"<signal name='InhibitorRemoved'><arg type='o' name='id'/></signal>"
	"</interface></node>";

static const char INHIBITOR_XML[] =
	"<node><interface name='org.gnome.SessionManager.Inhibitor'>"
	"<method name='GetAppId'><arg type='s' name='app_id' direction='out'/></method>"
	"<method name='GetClientId'><arg type='o' name='client_id' direction='out'/></method>"
	"<method name='GetReason'><arg type='s' name='reason' direction='out'/></method>"
	"<method name='GetFlags'><arg type='u' name='flags' direction='out'/></method>"
	"<method name='GetToplevelXid'><arg type='u' name='xid' direction='out'/></method>"
	"</interface></node>";

typedef struct {
	guint cookie, flags, reg, watch;
	char *app_id, *reason, *sender, *path;
} Inhibitor;

static GList *inhibitors;
static GDBusConnection *bus;
static GDBusNodeInfo *inhibitor_info;
static guint next_cookie = 1, next_client = 1;

static void end_refresh(void);

// ---- inhibitors ---------------------------------------------------------------------------------

static guint inhibited_actions(void) {
	guint f = 0;
	for (GList *l = inhibitors; l; l = l->next)
		f |= ((Inhibitor *)l->data)->flags;
	return f;
}

static void on_inhibitor_method(GDBusConnection *c, const char *sender, const char *path, const char *iface,
	const char *method, GVariant *params, GDBusMethodInvocation *inv, gpointer data) {
	Inhibitor *i = data;
	if (!strcmp(method, "GetAppId"))
		g_dbus_method_invocation_return_value(inv, g_variant_new("(s)", i->app_id));
	else if (!strcmp(method, "GetClientId"))
		g_dbus_method_invocation_return_value(inv, g_variant_new("(o)", "/"));
	else if (!strcmp(method, "GetReason"))
		g_dbus_method_invocation_return_value(inv, g_variant_new("(s)", i->reason));
	else if (!strcmp(method, "GetFlags"))
		g_dbus_method_invocation_return_value(inv, g_variant_new("(u)", i->flags));
	else if (!strcmp(method, "GetToplevelXid"))
		g_dbus_method_invocation_return_value(inv, g_variant_new("(u)", 0));
	else
		g_dbus_method_invocation_return_dbus_error(inv, "org.freedesktop.DBus.Error.UnknownMethod", method);
}

static void inhibitor_free(Inhibitor *i) {
	g_dbus_connection_unregister_object(bus, i->reg);
	g_bus_unwatch_name(i->watch);
	g_dbus_connection_emit_signal(bus, NULL, SM_PATH, SM_NAME, "InhibitorRemoved", g_variant_new("(o)", i->path), NULL);
	g_free(i->app_id);
	g_free(i->reason);
	g_free(i->sender);
	g_free(i->path);
	g_free(i);
}

static void remove_where(gboolean (*match)(Inhibitor *, gconstpointer), gconstpointer key) {
	gboolean changed = FALSE;
	for (GList *l = inhibitors; l;) {
		GList *next = l->next;
		if (match(l->data, key)) {
			inhibitor_free(l->data);
			inhibitors = g_list_delete_link(inhibitors, l);
			changed = TRUE;
		}
		l = next;
	}
	if (changed)
		end_refresh();
}

static gboolean by_cookie(Inhibitor *i, gconstpointer key) {
	return i->cookie == GPOINTER_TO_UINT(key);
}

static gboolean by_sender(Inhibitor *i, gconstpointer key) {
	return !strcmp(i->sender, key);
}

// The app quit or crashed without uninhibiting.
static void on_sender_vanished(GDBusConnection *c, const char *name, gpointer _) {
	remove_where(by_sender, name);
}

static guint add_inhibitor(const char *sender, const char *app_id, const char *reason, guint flags) {
	static const GDBusInterfaceVTable vtable = { on_inhibitor_method, NULL, NULL, { 0 } };
	Inhibitor *i = g_new0(Inhibitor, 1);
	i->cookie = next_cookie++;
	i->flags = flags;
	i->app_id = g_strdup(app_id);
	i->reason = g_strdup(reason);
	i->sender = g_strdup(sender);
	i->path = g_strdup_printf(SM_PATH "/Inhibitor%u", i->cookie);
	i->reg = g_dbus_connection_register_object(bus, i->path, inhibitor_info->interfaces[0], &vtable, i, NULL, NULL);
	i->watch = g_bus_watch_name_on_connection(bus, sender, G_BUS_NAME_WATCHER_FLAGS_NONE, NULL, on_sender_vanished, NULL, NULL);
	inhibitors = g_list_append(inhibitors, i);
	g_dbus_connection_emit_signal(bus, NULL, SM_PATH, SM_NAME, "InhibitorAdded", g_variant_new("(o)", i->path), NULL);
	g_message("inhibitor %u: %s (%s), flags %u", i->cookie, *app_id ? app_id : sender, reason, flags);
	end_refresh();
	return i->cookie;
}

// ---- org.gnome.SessionManager ----------------------------------------------------------------

static void on_sm_method(GDBusConnection *c, const char *sender, const char *path, const char *iface,
	const char *method, GVariant *params, GDBusMethodInvocation *inv, gpointer _) {
	if (!strcmp(method, "Inhibit")) {
		const char *app_id, *reason;
		guint xid, flags;
		g_variant_get(params, "(&su&su)", &app_id, &xid, &reason, &flags);
		g_dbus_method_invocation_return_value(inv, g_variant_new("(u)", add_inhibitor(sender, app_id, reason, flags)));
	} else if (!strcmp(method, "Uninhibit")) {
		guint cookie;
		g_variant_get(params, "(u)", &cookie);
		remove_where(by_cookie, GUINT_TO_POINTER(cookie));
		g_dbus_method_invocation_return_value(inv, NULL);
	} else if (!strcmp(method, "IsInhibited")) {
		guint flags;
		g_variant_get(params, "(u)", &flags);
		g_dbus_method_invocation_return_value(inv, g_variant_new("(b)", (inhibited_actions() & flags) != 0));
	} else if (!strcmp(method, "GetInhibitors")) {
		GVariantBuilder b;
		g_variant_builder_init(&b, G_VARIANT_TYPE("ao"));
		for (GList *l = inhibitors; l; l = l->next)
			g_variant_builder_add(&b, "o", ((Inhibitor *)l->data)->path);
		g_dbus_method_invocation_return_value(inv, g_variant_new("(ao)", &b));
	} else if (!strcmp(method, "RegisterClient")) {
		// GTK registers every app; we never send it end-session queries, so a path is enough.
		g_autofree char *client = g_strdup_printf(SM_PATH "/Client%u", next_client++);
		g_dbus_method_invocation_return_value(inv, g_variant_new("(o)", client));
	} else if (!strcmp(method, "UnregisterClient")) {
		g_dbus_method_invocation_return_value(inv, NULL);
	} else if (!strcmp(method, "Logout")) {
		guint mode; // 0 normal (ask), 1 no confirmation, 2 force
		g_variant_get(params, "(u)", &mode);
		g_dbus_method_invocation_return_value(inv, NULL);
		if (mode == 0)
			end_session_show(END_LOGOUT, FALSE);
		else
			g_spawn_command_line_async("niri msg action quit --skip-confirmation", NULL);
	} else if (!strcmp(method, "Shutdown") || !strcmp(method, "Reboot")) {
		g_dbus_method_invocation_return_value(inv, NULL);
		end_session_show(!strcmp(method, "Reboot") ? END_RESTART : END_POWEROFF, FALSE);
	} else if (!strcmp(method, "CanShutdown") || !strcmp(method, "IsSessionRunning")) {
		g_dbus_method_invocation_return_value(inv, g_variant_new("(b)", TRUE));
	} else {
		g_dbus_method_invocation_return_dbus_error(inv, "org.freedesktop.DBus.Error.UnknownMethod", method);
	}
}

static GVariant *on_sm_property(GDBusConnection *c, const char *sender, const char *path, const char *iface,
	const char *prop, GError **err, gpointer _) {
	if (!strcmp(prop, "SessionName"))
		return g_variant_new_string("lnome");
	if (!strcmp(prop, "SessionIsActive"))
		return g_variant_new_boolean(TRUE);
	if (!strcmp(prop, "InhibitedActions"))
		return g_variant_new_uint32(inhibited_actions());
	return NULL;
}

static void on_name_lost(GDBusConnection *c, const char *name, gpointer _) {
	g_warning("couldn't own %s (is gnome-session running?): logout inhibitors won't be seen", name);
}

void session_manager_start(void) {
	GError *err = NULL;
	bus = g_bus_get_sync(G_BUS_TYPE_SESSION, NULL, &err);
	if (!bus) {
		g_warning("session bus: %s", err->message);
		g_error_free(err);
		return;
	}
	GDBusNodeInfo *node = g_dbus_node_info_new_for_xml(SM_XML, NULL);
	inhibitor_info = g_dbus_node_info_new_for_xml(INHIBITOR_XML, NULL);
	static const GDBusInterfaceVTable vtable = { on_sm_method, on_sm_property, NULL, { 0 } };
	if (!g_dbus_connection_register_object(bus, SM_PATH, node->interfaces[0], &vtable, NULL, NULL, &err)) {
		g_warning("%s", err->message);
		g_error_free(err);
		return;
	}
	g_bus_own_name_on_connection(bus, SM_NAME, G_BUS_NAME_OWNER_FLAGS_NONE, NULL, on_name_lost, NULL, NULL);
}

// ---- the End Session dialog -----------------------------------------------------------------

static const struct {
	const char *title, *icon, *ok, *anyway;
} KINDS[] = {
	[END_LOGOUT] = { "Log Out", "system-log-out-symbolic", "Log Out", "Log Out Anyway" },
	[END_RESTART] = { "Restart", "system-reboot-symbolic", "Restart", "Restart Anyway" },
	[END_POWEROFF] = { "Power Off", "system-shutdown-symbolic", "Power Off", "Power Off Anyway" },
};

static struct {
	Card card;
	GtkWidget *body, *list, *ok, *cancel;
	EndKind kind;
	int left;
	guint timer;
	gboolean open, demo, blocked;
} end;

static void add_row(GIcon *icon, const char *icon_name, const char *name, const char *reason) {
	GtkWidget *row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 12);
	gtk_widget_add_css_class(row, "app-row");
	GtkWidget *img = icon ? gtk_image_new_from_gicon(icon) : gtk_image_new_from_icon_name(icon_name);
	gtk_image_set_pixel_size(GTK_IMAGE(img), 32);
	gtk_box_append(GTK_BOX(row), img);
	GtkWidget *text = gtk_box_new(GTK_ORIENTATION_VERTICAL, 2);
	gtk_widget_set_valign(text, GTK_ALIGN_CENTER);
	GtkWidget *n = gtk_label_new(name);
	gtk_widget_add_css_class(n, "app-name");
	gtk_label_set_xalign(GTK_LABEL(n), 0);
	gtk_box_append(GTK_BOX(text), n);
	if (reason && *reason) {
		GtkWidget *r = gtk_label_new(reason);
		gtk_widget_add_css_class(r, "app-reason");
		gtk_label_set_xalign(GTK_LABEL(r), 0);
		gtk_label_set_wrap(GTK_LABEL(r), TRUE);
		gtk_label_set_max_width_chars(GTK_LABEL(r), 40);
		gtk_box_append(GTK_BOX(text), r);
	}
	gtk_box_append(GTK_BOX(row), text);
	gtk_box_append(GTK_BOX(end.list), row);
}

static int add_app_rows(void) {
	int n = 0;
	for (GList *l = inhibitors; l; l = l->next) {
		Inhibitor *i = l->data;
		if (!(i->flags & INHIBIT_LOGOUT))
			continue;
		g_autofree char *desktop = g_strconcat(i->app_id, ".desktop", NULL);
		GDesktopAppInfo *info = *i->app_id ? g_desktop_app_info_new(desktop) : NULL;
		const char *name = info ? g_app_info_get_name(G_APP_INFO(info)) : *i->app_id ? i->app_id : "An application";
		add_row(info ? g_app_info_get_icon(G_APP_INFO(info)) : NULL, "application-x-executable", name, i->reason);
		g_clear_object(&info);
		n++;
	}
	return n;
}

// System-wide blockers (logind "block" inhibitors: package upgrades, disk jobs…) for Restart / Power Off.
static int add_system_rows(void) {
	GVariant *r = g_dbus_connection_call_sync(g_bus_get_sync(G_BUS_TYPE_SYSTEM, NULL, NULL), "org.freedesktop.login1",
		"/org/freedesktop/login1", "org.freedesktop.login1.Manager", "ListInhibitors", NULL,
		G_VARIANT_TYPE("(a(ssssuu))"), G_DBUS_CALL_FLAGS_NONE, 2000, NULL, NULL);
	if (!r)
		return 0;
	int n = 0;
	GVariantIter *it;
	const char *what, *who, *why, *mode;
	g_variant_get(r, "(a(ssssuu))", &it);
	while (g_variant_iter_next(it, "(&s&s&s&suu)", &what, &who, &why, &mode, NULL, NULL)) {
		if (strstr(what, "shutdown") && !strcmp(mode, "block")) {
			add_row(NULL, "system-run-symbolic", who, why);
			n++;
		}
	}
	g_variant_iter_free(it);
	g_variant_unref(r);
	return n;
}

static void update_body(void) {
	g_autofree char *text = NULL;
	if (end.blocked) {
		text = g_strdup("Some applications are busy or have unsaved work.");
	} else {
		const char *unit = end.left == 1 ? "second" : "seconds";
		if (end.kind == END_LOGOUT) {
			g_autofree char *me = user_real_name(g_get_user_name());
			text = g_strdup_printf("%s will be logged out automatically in %d %s.", me, end.left, unit);
		} else {
			text = g_strdup_printf("This computer will %s automatically in %d %s.",
				end.kind == END_RESTART ? "restart" : "power off", end.left, unit);
		}
	}
	gtk_label_set_text(GTK_LABEL(end.body), text);
}

static void end_close(void) {
	if (end.timer)
		g_source_remove(end.timer);
	end.timer = 0;
	if (end.open)
		gtk_window_destroy(GTK_WINDOW(end.card.window));
	end.open = FALSE;
}

static void login1_done(GObject *src, GAsyncResult *res, gpointer what) {
	GError *err = NULL;
	GVariant *r = g_dbus_connection_call_finish(G_DBUS_CONNECTION(src), res, &err);
	if (r)
		g_variant_unref(r);
	else {
		g_warning("%s failed: %s", (const char *)what, err->message);
		g_error_free(err);
	}
}

static void perform(void) {
	EndKind kind = end.kind;
	gboolean demo = end.demo;
	end_close();
	if (demo) {
		g_message("demo: would %s now", KINDS[kind].title);
		return;
	}
	if (kind == END_LOGOUT) {
		g_spawn_command_line_async("niri msg action quit --skip-confirmation", NULL);
		return;
	}
	// interactive=TRUE: polkit may ask (through our own agent) if another user is logged in.
	const char *method = kind == END_RESTART ? "Reboot" : "PowerOff";
	g_dbus_connection_call(g_bus_get_sync(G_BUS_TYPE_SYSTEM, NULL, NULL), "org.freedesktop.login1",
		"/org/freedesktop/login1", "org.freedesktop.login1.Manager", method, g_variant_new("(b)", TRUE), NULL,
		G_DBUS_CALL_FLAGS_ALLOW_INTERACTIVE_AUTHORIZATION, G_MAXINT, NULL, login1_done, (gpointer)method);
}

static gboolean tick(gpointer _) {
	if (--end.left <= 0) {
		end.timer = 0;
		perform();
		return G_SOURCE_REMOVE;
	}
	update_body();
	return G_SOURCE_CONTINUE;
}

static void end_refresh(void) {
	if (!end.open)
		return;
	GtkWidget *child;
	while ((child = gtk_widget_get_first_child(end.list)))
		gtk_box_remove(GTK_BOX(end.list), child);
	int n = add_app_rows();
	if (end.kind != END_LOGOUT)
		n += add_system_rows();
	if (end.demo && end.kind == END_LOGOUT) {
		add_row(NULL, "accessories-text-editor", "Text Editor", "Unsaved changes in “notes.txt”");
		n++;
	}
	gtk_widget_set_visible(end.list, n > 0);
	end.blocked = n > 0;
	gtk_button_set_label(GTK_BUTTON(end.ok), end.blocked ? KINDS[end.kind].anyway : KINDS[end.kind].ok);
	gtk_widget_remove_css_class(end.ok, end.blocked ? "suggested-action" : "destructive-action");
	gtk_widget_add_css_class(end.ok, end.blocked ? "destructive-action" : "suggested-action");
	if (end.blocked) { // no countdown while something would lose work
		if (end.timer)
			g_source_remove(end.timer);
		end.timer = 0;
	} else if (!end.timer) {
		end.left = COUNTDOWN;
		end.timer = g_timeout_add_seconds(1, tick, NULL);
	}
	update_body();
}

static void on_ok(GtkWidget *w, gpointer _) {
	perform();
}

static void on_cancel(GtkWidget *w, gpointer _) {
	end_close();
}

static gboolean on_close(GtkWindow *w, gpointer _) {
	end_close();
	return TRUE;
}

static gboolean on_key(GtkEventControllerKey *c, guint keyval, guint code, GdkModifierType m, gpointer _) {
	if (keyval == GDK_KEY_Escape) {
		end_close();
		return TRUE;
	}
	return FALSE;
}

void end_session_show(EndKind kind, gboolean demo) {
	if (end.open && end.kind == kind) {
		gtk_window_present(GTK_WINDOW(end.card.window));
		return;
	}
	end_close();
	end.kind = kind;
	end.demo = demo;
	end.open = TRUE;
	end.card = card_new(KINDS[kind].title);
	card_icon(&end.card, KINDS[kind].icon);
	card_label(&end.card, KINDS[kind].title, "title");
	end.body = card_label(&end.card, "", "body");
	end.list = gtk_box_new(GTK_ORIENTATION_VERTICAL, 0);
	gtk_widget_add_css_class(end.list, "apps");
	gtk_widget_set_margin_top(end.list, 6);
	gtk_box_append(GTK_BOX(end.card.box), end.list);
	end.cancel = card_button(&end.card, "Cancel", NULL, G_CALLBACK(on_cancel), NULL);
	end.ok = card_button(&end.card, KINDS[kind].ok, "suggested-action", G_CALLBACK(on_ok), NULL);
	g_signal_connect(end.card.window, "close-request", G_CALLBACK(on_close), NULL);
	GtkEventController *keys = gtk_event_controller_key_new();
	g_signal_connect(keys, "key-pressed", G_CALLBACK(on_key), NULL);
	gtk_widget_add_controller(end.card.window, keys);
	end_refresh();
	card_present(&end.card, end.blocked ? end.cancel : end.ok);
}
