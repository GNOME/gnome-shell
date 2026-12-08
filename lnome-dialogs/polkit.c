// The polkit authentication agent: polkitd asks us (over the system bus) to authenticate a user
// for an admin action, we show "Authentication Required", and polkit's own setuid helper
// (polkit-agent-helper-1) runs PAM. The typed password goes straight from the entry to the
// helper's stdin; it's never checked or kept here. Same protocol libpolkit-agent-1 speaks.
#include "dialogs.h"

#include <grp.h>
#include <pwd.h>
#include <string.h>
#include <unistd.h>

#define AGENT_PATH "/dev/lnome/Dialogs/PolkitAgent"
#define POLKIT_NAME "org.freedesktop.PolicyKit1"

static const char AGENT_XML[] =
	"<node><interface name='org.freedesktop.PolicyKit1.AuthenticationAgent'>"
	"<method name='BeginAuthentication'>"
	"<arg type='s' name='action_id' direction='in'/><arg type='s' name='message' direction='in'/>"
	"<arg type='s' name='icon_name' direction='in'/><arg type='a{ss}' name='details' direction='in'/>"
	"<arg type='s' name='cookie' direction='in'/><arg type='a(sa{sv})' name='identities' direction='in'/>"
	"</method>"
	"<method name='CancelAuthentication'><arg type='s' name='cookie' direction='in'/></method>"
	"</interface></node>";

typedef struct {
	GDBusMethodInvocation *inv;
	char *cookie; // NULL in the demo
	GPtrArray *users;
	char *user;
	Card card;
	GtkWidget *entry, *status, *ok, *avatar_box;
	GSubprocess *helper;
	GDataInputStream *out;
	GCancellable *cancel;
	gboolean asking;   // the helper waits for what's typed
	gboolean asked;    // …at least once since it started
	gboolean finished;
} Auth;

static GHashTable *auths; // cookie → Auth
static GDBusConnection *sys;
static char *polkit_owner;

static const char *helper_path(void) {
	const char *paths[] = { "/usr/lib/polkit-1/polkit-agent-helper-1", "/usr/libexec/polkit-agent-helper-1" };
	for (gsize i = 0; i < G_N_ELEMENTS(paths); i++)
		if (g_file_test(paths[i], G_FILE_TEST_IS_EXECUTABLE))
			return paths[i];
	return paths[0];
}

static void set_status(Auth *a, const char *text, const char *css) {
	gtk_label_set_text(GTK_LABEL(a->status), text ? text : "");
	gtk_widget_remove_css_class(a->status, "error");
	gtk_widget_remove_css_class(a->status, "info");
	if (css)
		gtk_widget_add_css_class(a->status, css);
	gtk_widget_set_visible(a->status, text && *text);
}

static void set_asking(Auth *a, gboolean asking) {
	a->asking = asking;
	gtk_widget_set_sensitive(a->entry, asking);
	if (asking)
		gtk_widget_grab_focus(a->entry);
}

static void stop_helper(Auth *a) {
	if (a->cancel)
		g_cancellable_cancel(a->cancel);
	if (a->helper)
		g_subprocess_force_exit(a->helper);
	g_clear_object(&a->cancel);
	g_clear_object(&a->out);
	g_clear_object(&a->helper);
	a->asking = FALSE;
}

static void finish(Auth *a, gboolean success, gboolean dismissed) {
	if (a->finished)
		return;
	a->finished = TRUE;
	if (a->inv) {
		if (success)
			g_dbus_method_invocation_return_value(a->inv, NULL);
		else
			g_dbus_method_invocation_return_dbus_error(a->inv, "org.freedesktop.PolicyKit1.Error.Cancelled",
				dismissed ? "Authentication dialog was dismissed by the user" : "Authentication was cancelled");
		a->inv = NULL;
	}
	stop_helper(a);
	if (a->cookie)
		g_hash_table_remove(auths, a->cookie);
	gtk_editable_set_text(GTK_EDITABLE(a->entry), "");
	gtk_window_destroy(GTK_WINDOW(a->card.window));
	g_free(a->cookie);
	g_free(a->user);
	g_ptr_array_unref(a->users);
	g_free(a);
}

static void start_helper(Auth *a);

static void failed(Auth *a) {
	gboolean retry = a->asked; // a helper that never asked anything would just fail again
	stop_helper(a);
	gtk_editable_set_text(GTK_EDITABLE(a->entry), "");
	set_status(a, "Sorry, that didn't work. Please try again.", "error");
	if (retry)
		start_helper(a);
	else
		gtk_widget_set_sensitive(a->ok, TRUE); // "Authenticate" starts over
}

static void read_next(Auth *a);

static void on_line(GObject *src, GAsyncResult *res, gpointer data) {
	GError *err = NULL;
	char *line = g_data_input_stream_read_line_finish_utf8(G_DATA_INPUT_STREAM(src), res, NULL, &err);
	if (g_error_matches(err, G_IO_ERROR, G_IO_ERROR_CANCELLED)) { // the Auth may be gone already
		g_error_free(err);
		return;
	}
	Auth *a = data;
	g_clear_error(&err);
	if (!line) { // the helper ended without SUCCESS
		failed(a);
		return;
	}
	const char *rest;
	if ((rest = strchr(line, ' ')))
		rest++;
	if (g_str_has_prefix(line, "PAM_PROMPT_ECHO_OFF ") || g_str_has_prefix(line, "PAM_PROMPT_ECHO_ON ")) {
		g_autofree char *prompt = g_strstrip(g_strdup(rest));
		gsize n = strlen(prompt);
		if (n && prompt[n - 1] == ':')
			prompt[n - 1] = '\0';
		g_object_set(a->entry, "placeholder-text", prompt, NULL);
		a->asked = TRUE;
		set_asking(a, TRUE);
		gtk_widget_set_sensitive(a->ok, TRUE);
	} else if (g_str_has_prefix(line, "PAM_ERROR_MSG ")) {
		set_status(a, rest, "error");
	} else if (g_str_has_prefix(line, "PAM_TEXT_INFO ")) { // e.g. "Place your finger on the reader"
		set_status(a, rest, "info");
	} else if (!strcmp(line, "SUCCESS")) {
		g_free(line);
		finish(a, TRUE, FALSE);
		return;
	} else if (!strcmp(line, "FAILURE")) {
		g_free(line);
		failed(a);
		return;
	}
	g_free(line);
	read_next(a);
}

static void read_next(Auth *a) {
	g_data_input_stream_read_line_async(a->out, G_PRIORITY_DEFAULT, a->cancel, on_line, a);
}

static void start_helper(Auth *a) {
	stop_helper(a);
	a->asked = FALSE;
	gtk_widget_set_sensitive(a->ok, FALSE);
	if (!a->cookie) { // demo: nothing to run
		a->asked = TRUE;
		set_asking(a, TRUE);
		gtk_widget_set_sensitive(a->ok, TRUE);
		return;
	}
	const char *argv[] = { helper_path(), a->user, NULL };
	GError *err = NULL;
	a->helper = g_subprocess_newv(argv, G_SUBPROCESS_FLAGS_STDIN_PIPE | G_SUBPROCESS_FLAGS_STDOUT_PIPE, &err);
	if (!a->helper) {
		set_status(a, err->message, "error");
		g_error_free(err);
		gtk_widget_set_sensitive(a->ok, TRUE);
		return;
	}
	// polkit ≥ 0.113 reads the cookie from stdin (never on the command line).
	g_autofree char *cookie = g_strconcat(a->cookie, "\n", NULL);
	g_output_stream_write_all(g_subprocess_get_stdin_pipe(a->helper), cookie, strlen(cookie), NULL, NULL, NULL);
	a->out = g_data_input_stream_new(g_subprocess_get_stdout_pipe(a->helper));
	a->cancel = g_cancellable_new();
	read_next(a);
}

static void on_ok(GtkWidget *w, Auth *a) {
	if (!a->asking) {
		set_status(a, NULL, NULL);
		start_helper(a);
		return;
	}
	if (!a->cookie) { // demo
		finish(a, TRUE, FALSE);
		return;
	}
	const char *text = gtk_editable_get_text(GTK_EDITABLE(a->entry));
	gsize n = strlen(text);
	char *line = g_malloc(n + 2);
	memcpy(line, text, n);
	line[n] = '\n';
	line[n + 1] = '\0';
	g_output_stream_write_all(g_subprocess_get_stdin_pipe(a->helper), line, n + 1, NULL, NULL, NULL);
	memset(line, 0, n + 2);
	g_free(line);
	gtk_editable_set_text(GTK_EDITABLE(a->entry), "");
	set_asking(a, FALSE);
	gtk_widget_set_sensitive(a->ok, FALSE);
	set_status(a, "Checking…", "info");
}

static void on_cancel(GtkWidget *w, Auth *a) {
	finish(a, FALSE, TRUE);
}

static gboolean on_close(GtkWindow *w, Auth *a) {
	finish(a, FALSE, TRUE);
	return TRUE;
}

static gboolean on_key(GtkEventControllerKey *c, guint keyval, guint code, GdkModifierType m, Auth *a) {
	if (keyval == GDK_KEY_Escape) {
		finish(a, FALSE, TRUE);
		return TRUE;
	}
	return FALSE;
}

static void show_user(Auth *a) {
	GtkWidget *old = gtk_widget_get_first_child(a->avatar_box);
	if (old)
		gtk_box_remove(GTK_BOX(a->avatar_box), old);
	gtk_box_prepend(GTK_BOX(a->avatar_box), card_avatar(a->user, 56));
}

static void on_user_picked(GObject *drop, GParamSpec *p, Auth *a) {
	guint i = gtk_drop_down_get_selected(GTK_DROP_DOWN(drop));
	if (i >= a->users->len || !strcmp(a->user, g_ptr_array_index(a->users, i)))
		return;
	g_free(a->user);
	a->user = g_strdup(g_ptr_array_index(a->users, i));
	show_user(a);
	set_status(a, NULL, NULL);
	start_helper(a);
}

static void add_unique(GPtrArray *users, const char *name) {
	for (guint i = 0; i < users->len; i++)
		if (!strcmp(g_ptr_array_index(users, i), name))
			return;
	g_ptr_array_add(users, g_strdup(name));
}

static GPtrArray *parse_users(GVariant *ids) {
	GPtrArray *users = g_ptr_array_new_with_free_func(g_free);
	GVariantIter it;
	const char *kind;
	GVariant *dict;
	g_variant_iter_init(&it, ids);
	while (g_variant_iter_next(&it, "(&s@a{sv})", &kind, &dict)) {
		guint32 id;
		if (!strcmp(kind, "unix-user") && g_variant_lookup(dict, "uid", "u", &id)) {
			struct passwd *pw = getpwuid(id);
			if (pw)
				add_unique(users, pw->pw_name);
		} else if (!strcmp(kind, "unix-group") && g_variant_lookup(dict, "gid", "u", &id)) {
			struct group *gr = getgrgid(id);
			for (char **m = gr ? gr->gr_mem : NULL; m && *m; m++)
				add_unique(users, *m);
		}
		g_variant_unref(dict);
	}
	return users;
}

// Yourself if you may authenticate, else the first non-root admin, else root.
static const char *pick_user(GPtrArray *users) {
	const char *me = g_get_user_name();
	for (guint i = 0; i < users->len; i++)
		if (!strcmp(g_ptr_array_index(users, i), me))
			return me;
	for (guint i = 0; i < users->len; i++)
		if (strcmp(g_ptr_array_index(users, i), "root"))
			return g_ptr_array_index(users, i);
	return g_ptr_array_index(users, 0);
}

static Auth *auth_show(const char *action, const char *message, const char *cookie, GPtrArray *users,
	GDBusMethodInvocation *inv) {
	Auth *a = g_new0(Auth, 1);
	a->inv = inv;
	a->cookie = g_strdup(cookie);
	a->users = users;
	a->user = g_strdup(pick_user(users));

	a->card = card_new("Authentication Required");
	card_icon(&a->card, "dialog-password-symbolic");
	card_label(&a->card, "Authentication Required", "title");
	card_label(&a->card, message && *message ? message : "An application wants to make a change that needs an administrator.", "body");

	a->avatar_box = gtk_box_new(GTK_ORIENTATION_VERTICAL, 6);
	gtk_widget_set_margin_top(a->avatar_box, 6);
	show_user(a);
	if (users->len > 1) {
		const char **names = g_new0(const char *, users->len + 1);
		char **owned = g_new0(char *, users->len + 1);
		guint selected = 0;
		for (guint i = 0; i < users->len; i++) {
			owned[i] = user_real_name(g_ptr_array_index(users, i));
			names[i] = owned[i];
			if (!strcmp(g_ptr_array_index(users, i), a->user))
				selected = i;
		}
		GtkWidget *drop = gtk_drop_down_new_from_strings(names);
		gtk_drop_down_set_selected(GTK_DROP_DOWN(drop), selected);
		gtk_widget_set_halign(drop, GTK_ALIGN_CENTER);
		g_signal_connect(drop, "notify::selected", G_CALLBACK(on_user_picked), a);
		gtk_box_append(GTK_BOX(a->avatar_box), drop);
		g_strfreev(owned);
		g_free(names);
	} else {
		g_autofree char *name = user_real_name(a->user);
		gtk_box_append(GTK_BOX(a->avatar_box), card_label(NULL, name, "name"));
	}
	gtk_box_append(GTK_BOX(a->card.box), a->avatar_box);

	a->entry = gtk_password_entry_new();
	gtk_password_entry_set_show_peek_icon(GTK_PASSWORD_ENTRY(a->entry), TRUE);
	gtk_widget_set_margin_top(a->entry, 6);
	gtk_widget_set_sensitive(a->entry, FALSE);
	g_signal_connect(a->entry, "activate", G_CALLBACK(on_ok), a);
	gtk_box_append(GTK_BOX(a->card.box), a->entry);
	a->status = card_label(&a->card, "", "info");
	gtk_widget_set_visible(a->status, FALSE);
	if (action && *action)
		card_label(&a->card, action, "detail");

	card_button(&a->card, "Cancel", NULL, G_CALLBACK(on_cancel), a);
	a->ok = card_button(&a->card, "Authenticate", "suggested-action", G_CALLBACK(on_ok), a);
	g_signal_connect(a->card.window, "close-request", G_CALLBACK(on_close), a);
	GtkEventController *keys = gtk_event_controller_key_new();
	g_signal_connect(keys, "key-pressed", G_CALLBACK(on_key), a);
	gtk_widget_add_controller(a->card.window, keys);

	if (a->cookie)
		g_hash_table_insert(auths, a->cookie, a);
	card_present(&a->card, NULL);
	start_helper(a);
	return a;
}

static gboolean from_polkitd(const char *sender) {
	if (polkit_owner && !g_strcmp0(sender, polkit_owner))
		return TRUE;
	// polkitd may have restarted since we registered.
	GVariant *r = g_dbus_connection_call_sync(sys, "org.freedesktop.DBus", "/org/freedesktop/DBus",
		"org.freedesktop.DBus", "GetNameOwner", g_variant_new("(s)", POLKIT_NAME), G_VARIANT_TYPE("(s)"),
		G_DBUS_CALL_FLAGS_NONE, -1, NULL, NULL);
	if (!r)
		return FALSE;
	g_free(polkit_owner);
	g_variant_get(r, "(s)", &polkit_owner);
	g_variant_unref(r);
	return !g_strcmp0(sender, polkit_owner);
}

static void on_method(GDBusConnection *c, const char *sender, const char *path, const char *iface,
	const char *method, GVariant *params, GDBusMethodInvocation *inv, gpointer _) {
	if (!from_polkitd(sender)) {
		g_dbus_method_invocation_return_dbus_error(inv, "org.freedesktop.DBus.Error.AccessDenied", "Only polkitd may call this");
		return;
	}
	if (!strcmp(method, "BeginAuthentication")) {
		const char *action, *message, *icon, *cookie;
		GVariant *details, *ids;
		g_variant_get(params, "(&s&s&s@a{ss}&s@a(sa{sv}))", &action, &message, &icon, &details, &cookie, &ids);
		GPtrArray *users = parse_users(ids);
		if (users->len == 0 || g_hash_table_contains(auths, cookie)) {
			g_ptr_array_unref(users);
			g_dbus_method_invocation_return_dbus_error(inv, "org.freedesktop.PolicyKit1.Error.Failed",
				"No user to authenticate as");
		} else {
			auth_show(action, message, cookie, users, inv);
		}
		g_variant_unref(details);
		g_variant_unref(ids);
	} else if (!strcmp(method, "CancelAuthentication")) {
		const char *cookie;
		g_variant_get(params, "(&s)", &cookie);
		Auth *a = g_hash_table_lookup(auths, cookie);
		if (a)
			finish(a, FALSE, FALSE);
		g_dbus_method_invocation_return_value(inv, NULL);
	} else {
		g_dbus_method_invocation_return_dbus_error(inv, "org.freedesktop.DBus.Error.UnknownMethod", method);
	}
}

// Our logind session: XDG_SESSION_ID, else the user's graphical ("display") session.
static char *find_session(void) {
	const char *env = g_getenv("XDG_SESSION_ID");
	if (env && *env)
		return g_strdup(env);
	g_autofree char *user_path = g_strdup_printf("/org/freedesktop/login1/user/_%u", (unsigned)getuid());
	GVariant *r = g_dbus_connection_call_sync(sys, "org.freedesktop.login1", user_path,
		"org.freedesktop.DBus.Properties", "Get", g_variant_new("(ss)", "org.freedesktop.login1.User", "Display"),
		G_VARIANT_TYPE("(v)"), G_DBUS_CALL_FLAGS_NONE, -1, NULL, NULL);
	if (!r)
		return NULL;
	GVariant *v;
	g_variant_get(r, "(v)", &v);
	char *id = NULL;
	g_variant_get(v, "(so)", &id, NULL);
	g_variant_unref(v);
	g_variant_unref(r);
	return id;
}

void polkit_agent_start(void) {
	GError *err = NULL;
	auths = g_hash_table_new(g_str_hash, g_str_equal);
	sys = g_bus_get_sync(G_BUS_TYPE_SYSTEM, NULL, &err);
	if (!sys) {
		g_warning("polkit: no system bus: %s", err->message);
		g_error_free(err);
		return;
	}
	GDBusNodeInfo *node = g_dbus_node_info_new_for_xml(AGENT_XML, NULL);
	static const GDBusInterfaceVTable vtable = { on_method, NULL, NULL, { 0 } };
	if (!g_dbus_connection_register_object(sys, AGENT_PATH, node->interfaces[0], &vtable, NULL, NULL, &err)) {
		g_warning("polkit: %s", err->message);
		g_error_free(err);
		return;
	}
	g_autofree char *session = find_session();
	if (!session) {
		g_warning("polkit: can't find our login session; no authentication agent");
		return;
	}
	GVariantBuilder b;
	g_variant_builder_init(&b, G_VARIANT_TYPE("a{sv}"));
	g_variant_builder_add(&b, "{sv}", "session-id", g_variant_new_string(session));
	const char *locale = g_getenv("LANG");
	GVariant *r = g_dbus_connection_call_sync(sys, POLKIT_NAME, "/org/freedesktop/PolicyKit1/Authority",
		"org.freedesktop.PolicyKit1.Authority", "RegisterAuthenticationAgent",
		g_variant_new("((sa{sv})ss)", "unix-session", &b, locale && *locale ? locale : "C", AGENT_PATH), NULL,
		G_DBUS_CALL_FLAGS_NONE, -1, NULL, &err);
	if (!r) {
		g_warning("polkit: couldn't register the authentication agent (is another one running?): %s", err->message);
		g_error_free(err);
		return;
	}
	g_variant_unref(r);
	from_polkitd(""); // cache polkitd's bus name
	g_message("polkit: authentication agent registered for session %s", session);
}

void polkit_demo(void) {
	GPtrArray *users = g_ptr_array_new_with_free_func(g_free);
	g_ptr_array_add(users, g_strdup(g_get_user_name()));
	auth_show("org.freedesktop.packagekit.package-install", "Authentication is required to install software.",
		NULL, users, NULL);
}
