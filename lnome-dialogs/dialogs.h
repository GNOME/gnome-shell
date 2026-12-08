// lnome-dialogs: the session's system dialogs, in one small GTK4 service started at login.
//   polkit.c  — the polkit authentication agent ("Authentication Required" for admin actions)
//   session.c — org.gnome.SessionManager (apps' logout inhibitors) and the Log Out / Restart /
//               Power Off dialog with its 60 s countdown
//   ui.c      — the shared dialog card (lnome-common/dialog-style.h)
#pragma once
#include <gtk/gtk.h>

extern GtkApplication *dialogs_app;

// ---- ui.c ----
typedef struct {
	GtkWidget *window, *box, *buttons;
} Card;

void ui_init(void);
Card card_new(const char *title);
GtkWidget *card_icon(Card *c, const char *icon_name);
GtkWidget *card_label(Card *c, const char *text, const char *css_class);
GtkWidget *card_avatar(const char *user, int size);
GtkWidget *card_button(Card *c, const char *label, const char *css_class, GCallback cb, gpointer data);
void card_present(Card *c, GtkWidget *focus);
char *user_real_name(const char *user);

// ---- polkit.c ----
void polkit_agent_start(void);
void polkit_demo(void);

// ---- session.c ----
typedef enum { END_LOGOUT, END_RESTART, END_POWEROFF } EndKind;
void session_manager_start(void);
void end_session_show(EndKind kind, gboolean demo);
