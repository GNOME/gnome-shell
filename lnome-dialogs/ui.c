// The dialog card shared by lnome-dialogs: icon, title, body, then whatever the dialog adds, and a
// row of equal pill buttons at the bottom.
#include "dialogs.h"
#include "../lnome-common/dialog-style.h"

#include <pwd.h>
#include <string.h>

void ui_init(void) {
	g_object_set(gtk_settings_get_default(), "gtk-application-prefer-dark-theme", TRUE, NULL);
	GtkCssProvider *css = gtk_css_provider_new();
	gtk_css_provider_load_from_data(css, LNOME_DIALOG_CSS, -1);
	gtk_style_context_add_provider_for_display(gdk_display_get_default(), GTK_STYLE_PROVIDER(css),
		GTK_STYLE_PROVIDER_PRIORITY_APPLICATION);
	g_object_unref(css);
}

Card card_new(const char *title) {
	Card c;
	c.window = gtk_application_window_new(dialogs_app);
	gtk_window_set_title(GTK_WINDOW(c.window), title);
	gtk_window_set_decorated(GTK_WINDOW(c.window), FALSE);
	gtk_window_set_resizable(GTK_WINDOW(c.window), FALSE);
	gtk_widget_add_css_class(c.window, "lnome-dialog");

	c.box = gtk_box_new(GTK_ORIENTATION_VERTICAL, 10);
	gtk_widget_add_css_class(c.box, "card");
	gtk_widget_set_size_request(c.box, 420, -1);
	gtk_window_set_child(GTK_WINDOW(c.window), c.box);

	c.buttons = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 10);
	gtk_box_set_homogeneous(GTK_BOX(c.buttons), TRUE);
	gtk_widget_set_margin_top(c.buttons, 12);
	return c;
}

GtkWidget *card_icon(Card *c, const char *icon_name) {
	GtkWidget *icon = gtk_image_new_from_icon_name(icon_name);
	gtk_image_set_pixel_size(GTK_IMAGE(icon), 40);
	gtk_widget_add_css_class(icon, "icon");
	gtk_box_append(GTK_BOX(c->box), icon);
	return icon;
}

GtkWidget *card_label(Card *c, const char *text, const char *css_class) {
	GtkWidget *l = gtk_label_new(text);
	gtk_widget_add_css_class(l, css_class);
	gtk_label_set_justify(GTK_LABEL(l), GTK_JUSTIFY_CENTER);
	gtk_label_set_wrap(GTK_LABEL(l), TRUE);
	gtk_label_set_wrap_mode(GTK_LABEL(l), PANGO_WRAP_WORD_CHAR);
	gtk_label_set_max_width_chars(GTK_LABEL(l), 46);
	if (c)
		gtk_box_append(GTK_BOX(c->box), l);
	return l;
}

// The user's picture (AccountsService, else ~/.face), round; a generic avatar icon otherwise.
GtkWidget *card_avatar(const char *user, int size) {
	char *paths[3] = { g_build_filename("/var/lib/AccountsService/icons", user, NULL), NULL, NULL };
	struct passwd *pw = getpwnam(user);
	if (pw)
		paths[1] = g_build_filename(pw->pw_dir, ".face", NULL);
	GtkWidget *frame = gtk_box_new(GTK_ORIENTATION_VERTICAL, 0);
	gtk_widget_add_css_class(frame, "avatar");
	gtk_widget_set_overflow(frame, GTK_OVERFLOW_HIDDEN);
	gtk_widget_set_size_request(frame, size, size);
	gtk_widget_set_halign(frame, GTK_ALIGN_CENTER);
	GtkWidget *child = NULL;
	for (int i = 0; i < 2 && !child; i++) {
		if (!paths[i] || !g_file_test(paths[i], G_FILE_TEST_IS_REGULAR))
			continue;
		// Scaled to a fixed square here: a picture's natural size would stretch the layout.
		GdkPixbuf *pb = gdk_pixbuf_new_from_file_at_scale(paths[i], size * 2, size * 2, FALSE, NULL);
		if (pb) {
			GdkTexture *t = gdk_texture_new_for_pixbuf(pb);
			child = gtk_image_new_from_paintable(GDK_PAINTABLE(t));
			gtk_image_set_pixel_size(GTK_IMAGE(child), size);
			g_object_unref(t);
			g_object_unref(pb);
		}
	}
	if (!child) {
		child = gtk_image_new_from_icon_name("avatar-default-symbolic");
		gtk_image_set_pixel_size(GTK_IMAGE(child), size * 2 / 3);
		gtk_widget_set_vexpand(child, TRUE);
	}
	gtk_box_append(GTK_BOX(frame), child);
	for (int i = 0; i < 3; i++)
		g_free(paths[i]);
	return frame;
}

GtkWidget *card_button(Card *c, const char *label, const char *css_class, GCallback cb, gpointer data) {
	GtkWidget *b = gtk_button_new_with_label(label);
	if (css_class)
		gtk_widget_add_css_class(b, css_class);
	g_signal_connect(b, "clicked", cb, data);
	gtk_box_append(GTK_BOX(c->buttons), b);
	return b;
}

void card_present(Card *c, GtkWidget *focus) {
	if (!gtk_widget_get_parent(c->buttons))
		gtk_box_append(GTK_BOX(c->box), c->buttons);
	gtk_window_present(GTK_WINDOW(c->window));
	if (focus)
		gtk_widget_grab_focus(focus);
}

// "Ada Lovelace" from the passwd comment field, else the login name.
char *user_real_name(const char *user) {
	struct passwd *pw = getpwnam(user);
	if (pw && pw->pw_gecos && *pw->pw_gecos) {
		gsize n = strcspn(pw->pw_gecos, ",");
		if (n)
			return g_strndup(pw->pw_gecos, n);
	}
	return g_strdup(user);
}
