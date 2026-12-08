// lnome-askpass: lnome's password prompt for ssh, ssh-add and git (SSH_ASKPASS, which git also
// uses when GIT_ASKPASS isn't set). Replaces whatever /usr/bin/ssh-askpass points to (on Debian
// often KDE's ksshaskpass, which drags in KDE Wallet).
//
// Protocol (ssh-askpass): the prompt is argv[1]; print the answer on stdout and exit 0, or exit 1
// to cancel. SSH_ASKPASS_PROMPT=confirm asks yes/no (exit status only); =none only shows a
// message (e.g. "touch your security key") until ssh kills us.
//
// Looks like the rest of lnome: dark rounded card, plain-language title, blue default button.
// The niri window rule for app-id dev.lnome.Askpass floats it, centres it and keeps it out of
// screenshots and screencasts.
#include <gtk/gtk.h>
#include <string.h>

typedef enum { K_SECRET, K_TEXT, K_YESNO, K_CONFIRM, K_NOTICE } Kind;

typedef struct {
	Kind kind;
	char *title;
	char *body;
	char *detail; // small dim line (a key's full path), may be NULL
	char *error;  // red line ("Wrong passphrase"), may be NULL
	const char *ok;
	const char *icon;
} Prompt;

static struct {
	Prompt p;
	GtkWidget *window, *entry, *focus;
	int status;
} app = { .status = 1 };

// Text between the first `a` and the next `b` after it (newly allocated), or NULL.
static char *between(const char *s, const char *a, const char *b) {
	const char *x = strstr(s, a);
	if (!x)
		return NULL;
	x += strlen(a);
	const char *y = strstr(x, b);
	return y ? g_strndup(x, y - x) : NULL;
}

static gboolean starts(const char *s, const char *prefix) {
	return g_str_has_prefix(s, prefix);
}

// "https://user@github.com/x.git" → host "github.com" (and user, if any).
static char *url_host(const char *url, char **user) {
	const char *s = strstr(url, "://");
	s = s ? s + 3 : url;
	const char *end = s + strcspn(s, "/");
	const char *at = memchr(s, '@', end - s);
	if (user)
		*user = at ? g_strndup(s, at - s) : NULL;
	return g_strndup(at ? at + 1 : s, end - (at ? at + 1 : s));
}

static void key_prompt(Prompt *p, char *path) {
	char *base = g_path_get_basename(path);
	p->kind = K_SECRET;
	p->title = g_strdup("Unlock SSH key");
	p->body = g_strdup_printf("Enter the passphrase for the key “%s”.", base);
	p->detail = path;
	p->ok = "Unlock";
	g_free(base);
}

static Prompt parse(const char *raw, const char *mode) {
	Prompt p = { .kind = K_SECRET, .ok = "OK", .icon = "dialog-password-symbolic" };
	g_autofree char *msg = g_strstrip(g_strdup(raw ? raw : ""));

	if (mode && !strcmp(mode, "confirm")) {
		p.kind = K_CONFIRM;
		p.title = g_strdup("Allow use of SSH key?");
		p.body = g_strdup(msg);
		p.ok = "Allow";
		return p;
	}
	if (mode && !strcmp(mode, "none")) {
		p.kind = K_NOTICE;
		p.title = g_strdup(strstr(msg, "presence") || strstr(msg, "touch") ? "Touch your security key"
										   : "SSH");
		p.body = g_strdup(msg);
		p.icon = "security-high-symbolic";
		return p;
	}
	if (strstr(msg, "(yes/no")) {
		// "The authenticity of host 'x (1.2.3.4)' can't be established.\n…fingerprint…\nAre you sure…"
		const char *q = strstr(msg, "Are you sure");
		g_autofree char *host = between(msg, "host '", "'");
		p.kind = K_YESNO;
		p.title = g_strdup("Unknown host");
		p.body = host ? g_strdup_printf("This is the first connection to %s. Check that the fingerprint "
						"below matches the one the server's owner publishes.",
					  host)
			      : g_strdup("This host isn't known yet.");
		// Show the fingerprint line ("ED25519 key fingerprint is SHA256:…"), else ssh's whole text.
		const char *f = strstr(msg, "fingerprint is ");
		if (f) { // → "ED25519 · SHA256:…"
			const char *line = f;
			while (line > msg && line[-1] != '\n')
				line--;
			g_autofree char *type = g_strndup(line, strcspn(line, " "));
			const char *fp = f + strlen("fingerprint is ");
			gsize n = strcspn(fp, "\n");
			if (n && fp[n - 1] == '.')
				n--;
			p.detail = g_strdup_printf("%s · %.*s", type, (int)n, fp);
		} else {
			p.detail = g_strstrip(g_strndup(msg, q ? (gsize)(q - msg) : strlen(msg)));
		}
		p.ok = "Connect";
		p.icon = "dialog-warning-symbolic";
		return p;
	}
	char *path;
	if ((path = between(msg, "passphrase for key '", "'"))) { // ssh
		key_prompt(&p, path);
		return p;
	}
	if (starts(msg, "Enter passphrase for ") || starts(msg, "Bad passphrase, try again for ")) { // ssh-add
		const char *s = strstr(msg, " for ") + 5;
		gsize n = strcspn(s, ":(");
		key_prompt(&p, g_strstrip(g_strndup(s, n)));
		if (starts(msg, "Bad"))
			p.error = g_strdup("Wrong passphrase. Try again.");
		return p;
	}
	if (starts(msg, "Username for '")) { // git over https
		g_autofree char *url = between(msg, "'", "'");
		g_autofree char *host = url_host(url ? url : "", NULL);
		p.kind = K_TEXT;
		p.title = g_strdup_printf("Sign in to %s", host);
		p.body = g_strdup("Username");
		p.ok = "Next";
		p.icon = "avatar-default-symbolic";
		return p;
	}
	if (starts(msg, "Password for '")) {
		g_autofree char *url = between(msg, "'", "'");
		g_autofree char *user = NULL;
		g_autofree char *host = url_host(url ? url : "", &user);
		p.title = g_strdup_printf("Sign in to %s", host);
		p.body = user ? g_strdup_printf("Password or access token for %s", user)
			      : g_strdup("Password or access token");
		p.ok = "Sign In";
		return p;
	}
	if (g_str_has_suffix(msg, "'s password:")) { // "user@host's password:"
		g_autofree char *who = g_strndup(msg, strlen(msg) - strlen("'s password:"));
		const char *at = strrchr(who, '@');
		p.title = g_strdup_printf("Log in to %s", at ? at + 1 : who);
		p.body = at ? g_strdup_printf("Password for %.*s", (int)(at - who), who) : g_strdup("Password");
		p.ok = "Log In";
		return p;
	}
	if (starts(msg, "Enter PIN for ")) {
		p.title = g_strdup("Security key PIN");
		p.body = g_strdup(msg);
		p.ok = "Unlock";
		p.icon = "security-high-symbolic";
		return p;
	}
	p.title = g_strdup("Authentication required");
	gsize n = strlen(msg);
	while (n && (msg[n - 1] == ':' || msg[n - 1] == ' '))
		n--;
	p.body = g_strndup(msg, n);
	return p;
}

static void finish(gboolean ok) {
	if (ok) {
		if (app.p.kind == K_YESNO)
			puts("yes");
		else if (app.entry)
			puts(gtk_editable_get_text(GTK_EDITABLE(app.entry)));
		fflush(stdout);
		app.status = 0;
	}
	if (app.entry)
		gtk_editable_set_text(GTK_EDITABLE(app.entry), "");
	gtk_window_destroy(GTK_WINDOW(app.window));
}

static void on_ok(GtkWidget *w, gpointer _) {
	finish(TRUE);
}

static void on_cancel(GtkWidget *w, gpointer _) {
	finish(FALSE);
}

static gboolean on_key(GtkEventControllerKey *c, guint keyval, guint code, GdkModifierType mods, gpointer _) {
	if (keyval == GDK_KEY_Escape) {
		finish(FALSE);
		return TRUE;
	}
	return FALSE;
}

static GtkWidget *label(const char *text, const char *css, gboolean wrap) {
	GtkWidget *l = gtk_label_new(text);
	gtk_widget_add_css_class(l, css);
	gtk_label_set_justify(GTK_LABEL(l), GTK_JUSTIFY_CENTER);
	if (wrap) {
		gtk_label_set_wrap(GTK_LABEL(l), TRUE);
		gtk_label_set_wrap_mode(GTK_LABEL(l), PANGO_WRAP_WORD_CHAR);
		gtk_label_set_max_width_chars(GTK_LABEL(l), 44);
	}
	return l;
}

static const char CSS[] =
	"window.lnome-askpass { background: #242428; color: #f0f0f5; border-radius: 18px; }"
	".lnome-askpass .card { padding: 26px 24px 20px 24px; }"
	".lnome-askpass .icon { color: #f0f0f5; margin-bottom: 4px; }"
	".lnome-askpass .title { font-size: 17px; font-weight: 700; }"
	".lnome-askpass .body { color: alpha(#f0f0f5, 0.85); }"
	".lnome-askpass .detail { color: alpha(#f0f0f5, 0.55); font-size: 12px; font-family: monospace; }"
	".lnome-askpass .error { color: #ff7b63; font-weight: 600; }"
	".lnome-askpass entry, .lnome-askpass passwordentry { background: alpha(white, 0.08); color: #f0f0f5;"
	"  border: none; border-radius: 10px; min-height: 40px; padding: 0 12px; box-shadow: none; outline: none; }"
	".lnome-askpass entry:focus-within, .lnome-askpass passwordentry:focus-within {"
	"  box-shadow: inset 0 0 0 2px #3584e4; }"
	".lnome-askpass button { background: alpha(white, 0.10); color: #f0f0f5; border: none; border-radius: 999px;"
	"  min-height: 40px; font-weight: 600; box-shadow: none; outline: none; }"
	".lnome-askpass button:hover { background: alpha(white, 0.16); }"
	".lnome-askpass button:focus-visible { box-shadow: inset 0 0 0 2px alpha(#3584e4, 0.8); }"
	".lnome-askpass button.suggested-action { background: #3584e4; color: white; }"
	".lnome-askpass button.suggested-action:hover { background: #4a92e8; }";

static void activate(GtkApplication *gapp, gpointer _) {
	g_object_set(gtk_settings_get_default(), "gtk-application-prefer-dark-theme", TRUE, NULL);
	GtkCssProvider *css = gtk_css_provider_new();
	gtk_css_provider_load_from_data(css, CSS, -1);
	gtk_style_context_add_provider_for_display(gdk_display_get_default(), GTK_STYLE_PROVIDER(css),
		GTK_STYLE_PROVIDER_PRIORITY_APPLICATION);
	g_object_unref(css);

	Prompt *p = &app.p;
	GtkWidget *win = app.window = gtk_application_window_new(gapp);
	gtk_window_set_title(GTK_WINDOW(win), p->title);
	gtk_window_set_decorated(GTK_WINDOW(win), FALSE);
	gtk_window_set_resizable(GTK_WINDOW(win), FALSE);
	gtk_window_set_default_size(GTK_WINDOW(win), 400, -1);
	gtk_widget_add_css_class(win, "lnome-askpass");

	GtkWidget *card = gtk_box_new(GTK_ORIENTATION_VERTICAL, 10);
	gtk_widget_add_css_class(card, "card");
	gtk_widget_set_size_request(card, 400, -1);

	GtkWidget *icon = gtk_image_new_from_icon_name(p->icon);
	gtk_image_set_pixel_size(GTK_IMAGE(icon), 40);
	gtk_widget_add_css_class(icon, "icon");
	gtk_box_append(GTK_BOX(card), icon);
	gtk_box_append(GTK_BOX(card), label(p->title, "title", TRUE));
	if (p->body && *p->body)
		gtk_box_append(GTK_BOX(card), label(p->body, "body", TRUE));
	if (p->detail && *p->detail) {
		GtkWidget *d = label(p->detail, "detail", p->kind == K_YESNO);
		if (p->kind != K_YESNO)
			gtk_label_set_ellipsize(GTK_LABEL(d), PANGO_ELLIPSIZE_MIDDLE);
		gtk_label_set_selectable(GTK_LABEL(d), p->kind == K_YESNO); // so it can be copied
		gtk_widget_set_focusable(d, FALSE); // …without opening fully selected
		gtk_box_append(GTK_BOX(card), d);
	}

	if (p->kind == K_SECRET || p->kind == K_TEXT) {
		if (p->kind == K_SECRET) {
			app.entry = gtk_password_entry_new();
			gtk_password_entry_set_show_peek_icon(GTK_PASSWORD_ENTRY(app.entry), TRUE);
		} else {
			app.entry = gtk_entry_new();
		}
		gtk_widget_set_margin_top(app.entry, 8);
		g_signal_connect(app.entry, "activate", G_CALLBACK(on_ok), NULL);
		gtk_box_append(GTK_BOX(card), app.entry);
	}
	if (p->error)
		gtk_box_append(GTK_BOX(card), label(p->error, "error", TRUE));

	GtkWidget *buttons = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 10);
	gtk_box_set_homogeneous(GTK_BOX(buttons), TRUE);
	gtk_widget_set_margin_top(buttons, 12);
	GtkWidget *cancel = gtk_button_new_with_label(p->kind == K_CONFIRM ? "Deny" : "Cancel");
	g_signal_connect(cancel, "clicked", G_CALLBACK(on_cancel), NULL);
	gtk_box_append(GTK_BOX(buttons), cancel);
	if (p->kind != K_NOTICE) {
		GtkWidget *ok = gtk_button_new_with_label(p->ok);
		gtk_widget_add_css_class(ok, "suggested-action");
		g_signal_connect(ok, "clicked", G_CALLBACK(on_ok), NULL);
		gtk_box_append(GTK_BOX(buttons), ok);
		if (!app.entry)
			app.focus = ok;
	}
	gtk_box_append(GTK_BOX(card), buttons);

	GtkEventController *keys = gtk_event_controller_key_new();
	g_signal_connect(keys, "key-pressed", G_CALLBACK(on_key), NULL);
	gtk_widget_add_controller(win, keys);

	gtk_window_set_child(GTK_WINDOW(win), card);
	gtk_window_present(GTK_WINDOW(win));
	if (app.entry)
		gtk_widget_grab_focus(app.entry);
	else if (app.focus)
		gtk_widget_grab_focus(app.focus);
}

int main(int argc, char **argv) {
	// The GL renderer stalls new windows on NVIDIA (Debian 12); the prompt should be instant.
	g_setenv("GSK_RENDERER", "cairo", FALSE);
	const char *msg = argc > 1 ? argv[1] : "";
	if (argc > 1 && !strcmp(argv[1], "--parse")) { // for tests: print how a prompt is understood
		Prompt p = parse(argc > 2 ? argv[2] : "", g_getenv("SSH_ASKPASS_PROMPT"));
		printf("kind=%d title=%s | body=%s | detail=%s | error=%s | ok=%s\n", p.kind, p.title, p.body,
			p.detail ? p.detail : "", p.error ? p.error : "", p.ok);
		return 0;
	}
	app.p = parse(msg, g_getenv("SSH_ASKPASS_PROMPT"));

	GtkApplication *gapp = gtk_application_new("dev.lnome.Askpass", G_APPLICATION_NON_UNIQUE);
	g_signal_connect(gapp, "activate", G_CALLBACK(activate), NULL);
	// The prompt isn't a file to open: give GApplication only the program name.
	char *args[] = { argv[0], NULL };
	g_application_run(G_APPLICATION(gapp), 1, args);
	g_object_unref(gapp);
	return app.status;
}
